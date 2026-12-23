//! Cookie jar with full partitioning: every cookie is keyed by the top-level site it was
//! set under, so a third party sees a different jar on every site (no cross-site tracking).
//! Honours `Domain`, `Path`, `Secure`, `HttpOnly`, `SameSite`, `Max-Age` and `Expires`.
//! Persistent cookies (those with an expiry) can be written through to SQLite
//! ([`CookieJar::open`]); session cookies live only in memory.

use std::time::{Duration, Instant};

use cookie::{Cookie, SameSite};
use url::Url;

use crate::schema::{self, Migration, SchemaError};

/// `cookies.db` schema history; see [`crate::schema`]. Append only.
const MIGRATIONS: &[Migration] = &[
    // v1: the schema before versioning.
    Migration::Sql(
        "CREATE TABLE IF NOT EXISTS cookies (
         name TEXT NOT NULL, value TEXT NOT NULL, domain TEXT NOT NULL, host_only INTEGER NOT NULL,
         path TEXT NOT NULL, secure INTEGER NOT NULL, http_only INTEGER NOT NULL, same_site TEXT NOT NULL,
         expires INTEGER NOT NULL, partition TEXT NOT NULL,
         PRIMARY KEY (name, domain, path, partition)
     );",
    ),
    // v2: partitions by registrable domain (public-suffix list).
    Migration::Code(repartition_with_public_suffixes),
];

#[derive(Debug, Clone)]
pub struct StoredCookie {
    pub name: String,
    pub value: String,
    pub domain: String,
    pub host_only: bool,
    pub path: String,
    pub secure: bool,
    pub http_only: bool,
    pub same_site: SameSite,
    pub expires: Option<Instant>,
    /// Top-level site the cookie belongs to.
    pub partition: String,
}

#[derive(Default)]
pub struct CookieJar {
    cookies: Vec<StoredCookie>,
    /// Write-through store for persistent cookies.
    store: Option<rusqlite::Connection>,
}

/// Longest a cookie is kept, whatever it says (RFC 6265bis §5.5).
const MAX_AGE: Duration = Duration::from_secs(400 * 24 * 3600);
/// Largest cookie (name and value).
const MAX_COOKIE: usize = 4096;
/// Most cookies of a domain in a partition: the oldest go first.
const MAX_PER_DOMAIN: usize = 180;

/// An `Instant` for a wall-clock time (Unix ms); past times map to now (expired).
fn instant_from_unix_ms(ms: i64) -> Instant {
    let now_ms = crate::cache::unix_ms(std::time::SystemTime::now());
    Instant::now() + Duration::from_millis(ms.saturating_sub(now_ms).max(0) as u64).min(MAX_AGE)
}

/// The site of a URL: its registrable domain (eTLD+1) per the public-suffix list, so
/// `a.example.co.uk` is `example.co.uk` and `foo.github.io` is its own site. IP
/// addresses, and hosts that are themselves a public suffix, are their own site.
pub fn site_of(url: &Url) -> String {
    site_of_host(url.host_str().unwrap_or_default())
}

/// [`site_of`] for a bare host name.
pub fn site_of_host(host: &str) -> String {
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    if host.starts_with('[') || host.parse::<std::net::IpAddr>().is_ok() {
        return host;
    }
    psl::domain_str(&host).map_or_else(|| host.clone(), str::to_string)
}

/// Whether `domain` is a public suffix (`com`, `co.uk`, `github.io`, …), on which no
/// site may set a cookie for others.
fn is_public_suffix(domain: &str) -> bool {
    domain.parse::<std::net::IpAddr>().is_err() && psl::suffix_str(domain) == Some(domain)
}

/// cookies.db v2: partitions were "the last two host labels", which put every
/// `*.co.uk` site in one partition. Recompute them with the public-suffix list and drop
/// cookies that were set for a public suffix.
///
/// The old partition doesn't keep the top-level host, so where it was a public suffix
/// the cookie's own site stands in for it (right for first-party cookies, which is
/// what persistent cookies almost always are).
fn repartition_with_public_suffixes(conn: &rusqlite::Connection) -> rusqlite::Result<()> {
    let rows: Vec<(i64, String, String)> = {
        let mut stmt = conn.prepare("SELECT rowid, domain, partition FROM cookies")?;
        stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?.collect::<Result<_, _>>()?
    };
    for (rowid, domain, partition) in rows {
        if is_public_suffix(&domain) {
            conn.execute("DELETE FROM cookies WHERE rowid = ?1", [rowid])?;
            continue;
        }
        let site = if psl::domain_str(&partition) == Some(partition.as_str()) { partition.clone() } else { site_of_host(&domain) };
        if site != partition {
            conn.execute("UPDATE OR REPLACE cookies SET partition = ?1 WHERE rowid = ?2", rusqlite::params![site, rowid])?;
        }
    }
    Ok(())
}

fn default_path(url: &Url) -> String {
    let p = url.path();
    match p.rfind('/') {
        Some(0) | None => "/".into(),
        Some(i) => p[..i].into(),
    }
}

fn domain_matches(host: &str, domain: &str) -> bool {
    host == domain || (host.ends_with(domain) && host[..host.len() - domain.len()].ends_with('.'))
}

fn path_matches(req: &str, cookie: &str) -> bool {
    req == cookie || (req.starts_with(cookie) && (cookie.ends_with('/') || req[cookie.len()..].starts_with('/')))
}

impl CookieJar {
    /// Stores a `Set-Cookie` header received for `url` while browsing `top_level`.
    pub fn set_from_header(&mut self, url: &Url, top_level: &Url, header: &str) {
        let Ok(c) = Cookie::parse(header.to_string()) else { return };
        let long = |s: Option<&str>| s.is_some_and(|s| s.len() > 1024);
        if c.name().len() + c.value().len() > MAX_COOKIE || long(c.path()) || long(c.domain()) {
            return;
        }
        let host = url.host_str().unwrap_or_default().to_ascii_lowercase();
        let (domain, host_only) = match c.domain() {
            Some(d) => {
                let d = d.trim_start_matches('.').trim_end_matches('.').to_ascii_lowercase();
                if is_public_suffix(&d) {
                    // RFC 6265 §5.3 step 5: a public suffix is only allowed as the host
                    // itself, and then the cookie is host-only.
                    if d != host {
                        return;
                    }
                    (host.clone(), true)
                } else if !domain_matches(&host, &d) {
                    // A cookie for an unrelated domain.
                    return;
                } else {
                    (d, false)
                }
            }
            None => (host.clone(), true),
        };
        let secure = c.secure().unwrap_or(false);
        if secure && url.scheme() != "https" {
            return;
        }
        // Max-Age wins over Expires (RFC 6265 §5.3 step 3).
        let expires = match (c.max_age(), c.expires_datetime()) {
            (Some(age), _) => {
                let secs = age.whole_seconds();
                Some(Instant::now() + Duration::from_secs(secs.max(0) as u64).min(MAX_AGE))
            }
            (None, Some(at)) => {
                let ms = at.unix_timestamp_nanos() / 1_000_000;
                Some(instant_from_unix_ms(ms as i64))
            }
            (None, None) => None,
        };
        let stored = StoredCookie {
            name: c.name().to_string(),
            value: c.value().to_string(),
            domain,
            host_only,
            path: c.path().map_or_else(|| default_path(url), str::to_string),
            secure,
            http_only: c.http_only().unwrap_or(false),
            same_site: c.same_site().unwrap_or(SameSite::Lax),
            expires,
            partition: site_of(top_level),
        };
        self.cookies
            .retain(|o| !(o.name == stored.name && o.domain == stored.domain && o.path == stored.path && o.partition == stored.partition));
        let live = stored.expires.is_none_or(|e| e > Instant::now());
        self.persist(&stored, live);
        if live {
            let same = |o: &StoredCookie| o.domain == stored.domain && o.partition == stored.partition;
            while self.cookies.iter().filter(|o| same(o)).count() >= MAX_PER_DOMAIN {
                let Some(i) = self.cookies.iter().position(same) else { break };
                let old = self.cookies.remove(i);
                self.persist(&old, false);
            }
            self.cookies.push(stored);
        }
    }

    /// A jar backed by the SQLite database at `path`: loads the unexpired persistent
    /// cookies and writes changes through. Falls back to memory only on error.
    pub fn open(path: &std::path::Path) -> Self {
        let conn = (|| -> Result<rusqlite::Connection, SchemaError> {
            if let Some(dir) = path.parent() {
                let _ = std::fs::create_dir_all(dir);
            }
            let mut conn = rusqlite::Connection::open(path)?;
            conn.execute_batch("PRAGMA journal_mode = WAL;")?;
            schema::migrate(&mut conn, "cookies.db", MIGRATIONS)?;
            let now = crate::cache::unix_ms(std::time::SystemTime::now());
            conn.execute("DELETE FROM cookies WHERE expires <= ?1", [now])?;
            Ok(conn)
        })();
        let conn = match conn {
            Ok(c) => c,
            Err(e) => {
                tracing::warn!(path = %path.display(), error = %e, "cookie store unavailable; cookies won't persist");
                return Self::default();
            }
        };
        let mut cookies = Vec::new();
        if let Ok(mut stmt) =
            conn.prepare("SELECT name, value, domain, host_only, path, secure, http_only, same_site, expires, partition FROM cookies")
            && let Ok(rows) = stmt.query_map([], |r| {
                Ok(StoredCookie {
                    name: r.get(0)?,
                    value: r.get(1)?,
                    domain: r.get(2)?,
                    host_only: r.get(3)?,
                    path: r.get(4)?,
                    secure: r.get(5)?,
                    http_only: r.get(6)?,
                    same_site: match r.get::<_, String>(7)?.as_str() {
                        "Strict" => SameSite::Strict,
                        "None" => SameSite::None,
                        _ => SameSite::Lax,
                    },
                    expires: Some(instant_from_unix_ms(r.get(8)?)),
                    partition: r.get(9)?,
                })
            })
        {
            cookies.extend(rows.flatten());
        }
        tracing::debug!(count = cookies.len(), "cookies restored");
        Self { cookies, store: Some(conn) }
    }

    /// Writes a persistent cookie through (or deletes its row when it expired or
    /// became a session cookie).
    fn persist(&self, c: &StoredCookie, live: bool) {
        let Some(conn) = &self.store else { return };
        let key = rusqlite::params![c.name, c.domain, c.path, c.partition];
        let _ = conn.execute("DELETE FROM cookies WHERE name = ?1 AND domain = ?2 AND path = ?3 AND partition = ?4", key);
        let Some(exp) = c.expires.filter(|_| live) else { return };
        let exp_ms = crate::cache::unix_ms(std::time::SystemTime::now()) + exp.saturating_duration_since(Instant::now()).as_millis() as i64;
        let same_site = match c.same_site {
            SameSite::Strict => "Strict",
            SameSite::None => "None",
            _ => "Lax",
        };
        let _ = conn.execute(
            "INSERT INTO cookies (name, value, domain, host_only, path, secure, http_only, same_site, expires, partition)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            rusqlite::params![c.name, c.value, c.domain, c.host_only, c.path, c.secure, c.http_only, same_site, exp_ms, c.partition],
        );
    }

    /// Removes every cookie (memory and disk).
    pub fn clear(&mut self) {
        self.cookies.clear();
        if let Some(conn) = &self.store {
            let _ = conn.execute("DELETE FROM cookies", []);
        }
    }

    /// The `Cookie` header value for a request to `url` made while browsing `top_level`.
    pub fn header_for(&mut self, url: &Url, top_level: &Url) -> Option<String> {
        self.matching(url, top_level, true)
    }

    /// `document.cookie` for a top-level page at `url`: like the request header, minus
    /// `HttpOnly` cookies.
    pub fn script_cookies(&mut self, url: &Url) -> String {
        self.script_cookies_in(url, url)
    }

    /// `document.cookie` for a page at `url` inside the top-level page at `top`.
    pub fn script_cookies_in(&mut self, url: &Url, top: &Url) -> String {
        self.matching(url, top, false).unwrap_or_default()
    }

    /// `document.cookie = "…"` from a page at `url`. Scripts can't create `HttpOnly`
    /// cookies or overwrite existing ones.
    pub fn set_from_script(&mut self, url: &Url, value: &str) {
        self.set_from_script_in(url, url, value)
    }

    /// `document.cookie = "…"` from a page at `url` inside the top-level page at `top`.
    pub fn set_from_script_in(&mut self, url: &Url, top: &Url, value: &str) {
        let Ok(c) = Cookie::parse(value.to_string()) else { return };
        if c.http_only().unwrap_or(false) {
            return;
        }
        let partition = site_of(top);
        let clobbers_http_only = self.cookies.iter().any(|o| {
            o.http_only && o.name == c.name() && o.partition == partition && domain_matches(url.host_str().unwrap_or_default(), &o.domain)
        });
        if !clobbers_http_only {
            self.set_from_header(url, top, value);
        }
    }

    fn matching(&mut self, url: &Url, top_level: &Url, include_http_only: bool) -> Option<String> {
        let now = Instant::now();
        self.cookies.retain(|c| c.expires.is_none_or(|e| e > now));
        let host = url.host_str().unwrap_or_default().to_ascii_lowercase();
        let partition = site_of(top_level);
        let cross_site = site_of(url) != partition;
        let mut out = String::new();
        for c in &self.cookies {
            let host_ok = if c.host_only { host == c.domain } else { domain_matches(&host, &c.domain) };
            let ok = c.partition == partition
                && host_ok
                && path_matches(url.path(), &c.path)
                && (!c.secure || url.scheme() == "https")
                && !(cross_site && c.same_site != SameSite::None)
                && (include_http_only || !c.http_only);
            if ok {
                if !out.is_empty() {
                    out.push_str("; ");
                }
                out.push_str(&c.name);
                out.push('=');
                out.push_str(&c.value);
            }
        }
        (!out.is_empty()).then_some(out)
    }

    pub fn len(&self) -> usize {
        self.cookies.len()
    }

    pub fn is_empty(&self) -> bool {
        self.cookies.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn u(s: &str) -> Url {
        Url::parse(s).unwrap()
    }

    #[test]
    fn sites_follow_the_public_suffix_list() {
        assert_eq!(site_of(&u("https://www.example.com/")), "example.com");
        assert_eq!(site_of(&u("https://news.bbc.co.uk/")), "bbc.co.uk");
        assert_eq!(site_of(&u("https://a.b.example.co.uk/")), "example.co.uk");
        assert_eq!(site_of(&u("https://alice.github.io/")), "alice.github.io");
        assert_ne!(site_of(&u("https://alice.github.io/")), site_of(&u("https://bob.github.io/")));
        assert_eq!(site_of(&u("http://127.0.0.1:8080/")), "127.0.0.1");
        assert_eq!(site_of(&u("http://localhost/")), "localhost");
    }

    #[test]
    fn sites_under_one_public_suffix_dont_share_cookies() {
        let mut jar = CookieJar::default();
        let (a, b) = (u("https://a.co.uk/"), u("https://b.co.uk/"));
        jar.set_from_header(&a, &a, "id=a; Path=/");
        jar.set_from_header(&b, &b, "id=b; Path=/");
        assert_eq!(jar.header_for(&a, &a).as_deref(), Some("id=a"));
        assert_eq!(jar.header_for(&b, &b).as_deref(), Some("id=b"));
        // Embedded in the other site, each gets that site's partition, which has nothing
        // for it.
        assert_eq!(jar.header_for(&a, &b), None);
    }

    #[test]
    fn cookies_for_a_public_suffix_are_rejected() {
        let mut jar = CookieJar::default();
        let page = u("https://www.bbc.co.uk/");
        jar.set_from_header(&page, &page, "evil=1; Domain=co.uk; Path=/");
        jar.set_from_header(&page, &page, "evil=2; Domain=.uk; Path=/");
        jar.set_from_header(&page, &page, "ok=1; Domain=bbc.co.uk; Path=/");
        assert_eq!(jar.header_for(&page, &page).as_deref(), Some("ok=1"));
        let other = u("https://news.bbc.co.uk/");
        assert_eq!(jar.header_for(&other, &other).as_deref(), Some("ok=1"), "Domain=bbc.co.uk covers subdomains");
        let stranger = u("https://www.itv.co.uk/");
        assert_eq!(jar.header_for(&stranger, &stranger), None);
        // A host that is itself a public suffix may only set host-only cookies.
        let gh = u("https://github.io/");
        jar.set_from_header(&gh, &gh, "x=1; Domain=github.io; Path=/");
        assert_eq!(jar.header_for(&gh, &gh).as_deref(), Some("x=1"));
        let alice = u("https://alice.github.io/");
        assert_eq!(jar.header_for(&alice, &gh), None, "not sent to subdomains");
    }

    #[test]
    fn v1_cookie_store_is_repartitioned() {
        let dir = std::env::temp_dir().join(format!("oxide-test-cookies-v1-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let db = dir.join("cookies.db");
        {
            let conn = rusqlite::Connection::open(&db).unwrap();
            MIGRATIONS[0].apply(&conn).unwrap();
            conn.execute_batch("PRAGMA user_version = 1").unwrap();
            let far = crate::cache::unix_ms(std::time::SystemTime::now()) + 3_600_000;
            let row = "INSERT INTO cookies VALUES (?1, '1', ?2, 0, '/', 1, 0, 'Lax', ?3, ?4)";
            // v1 put every *.co.uk site in the "co.uk" partition.
            conn.execute(row, rusqlite::params!["bbc", "bbc.co.uk", far, "co.uk"]).unwrap();
            conn.execute(row, rusqlite::params!["plain", "example.com", far, "example.com"]).unwrap();
            // v1 accepted Domain=co.uk.
            conn.execute(row, rusqlite::params!["evil", "co.uk", far, "co.uk"]).unwrap();
        }
        let mut jar = CookieJar::open(&db);
        assert_eq!(schema::version(jar.store.as_ref().unwrap()).unwrap() as usize, MIGRATIONS.len());
        let bbc = u("https://www.bbc.co.uk/");
        assert_eq!(jar.header_for(&bbc, &bbc).as_deref(), Some("bbc=1"));
        let ex = u("https://example.com/");
        assert_eq!(jar.header_for(&ex, &ex).as_deref(), Some("plain=1"));
        assert_eq!(jar.len(), 2, "the public-suffix cookie was dropped");
        drop(jar);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn persistent_cookies_survive_a_restart() {
        let dir = std::env::temp_dir().join(format!("oxide-test-cookies-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let db = dir.join("cookies.db");
        let page = u("https://site.example/");
        {
            let mut jar = CookieJar::open(&db);
            jar.set_from_header(&page, &page, "keep=1; Max-Age=3600; Path=/; HttpOnly");
            jar.set_from_header(&page, &page, "until=2; Expires=Wed, 01 Jan 2120 00:00:00 GMT; Path=/");
            jar.set_from_header(&page, &page, "session=3; Path=/");
            jar.set_from_header(&page, &page, "gone=4; Max-Age=3600; Path=/");
            jar.set_from_header(&page, &page, "gone=; Max-Age=0; Path=/");
        }
        let mut jar = CookieJar::open(&db);
        assert_eq!(jar.header_for(&page, &page).unwrap(), "keep=1; until=2", "session and deleted cookies don't come back");
        jar.clear();
        assert!(CookieJar::open(&db).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A `cookies.db` as builds before schema versioning left it, holding one
    /// persistent cookie for `site.example`.
    fn write_unversioned_jar(db: &std::path::Path) {
        std::fs::create_dir_all(db.parent().unwrap()).unwrap();
        let conn = rusqlite::Connection::open(db).unwrap();
        MIGRATIONS[0].apply(&conn).unwrap();
        let far = crate::cache::unix_ms(std::time::SystemTime::now()) + 3_600_000;
        conn.execute("INSERT INTO cookies VALUES ('old', '1', 'site.example', 1, '/', 0, 0, 'Lax', ?1, 'site.example')", [far]).unwrap();
        assert_eq!(schema::version(&conn).unwrap(), 0);
    }

    #[test]
    fn unversioned_cookie_store_is_migrated_with_its_cookies() {
        let dir = std::env::temp_dir().join(format!("oxide-test-cookies-v0-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let db = dir.join("cookies.db");
        write_unversioned_jar(&db);
        let page = u("https://site.example/");
        let mut jar = CookieJar::open(&db);
        assert_eq!(jar.header_for(&page, &page).as_deref(), Some("old=1"));
        assert_eq!(schema::version(jar.store.as_ref().unwrap()).unwrap() as usize, MIGRATIONS.len());
        drop(jar);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cookie_store_from_a_newer_build_falls_back_to_memory() {
        let dir = std::env::temp_dir().join(format!("oxide-test-cookies-newer-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let db = dir.join("cookies.db");
        write_unversioned_jar(&db);
        rusqlite::Connection::open(&db).unwrap().execute_batch("PRAGMA user_version = 999").unwrap();
        let jar = CookieJar::open(&db);
        assert!(jar.is_empty() && jar.store.is_none(), "an unknown schema isn't read or written");
        drop(jar);
        let conn = rusqlite::Connection::open(&db).unwrap();
        let rows: i64 = conn.query_row("SELECT count(*) FROM cookies", [], |r| r.get(0)).unwrap();
        assert_eq!(rows, 1);
        drop(conn);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cookies_have_limits() {
        let url = Url::parse("https://a.test/").unwrap();
        let mut jar = CookieJar::default();
        for age in ["Max-Age=9223372036854775807", "Expires=Fri, 31 Dec 9999 23:59:59 GMT"] {
            jar.set_from_header(&url, &url, &format!("a=1; {age}"));
            assert!(jar.cookies[0].expires.unwrap() <= Instant::now() + MAX_AGE, "{age}");
        }
        jar.set_from_header(&url, &url, "a=1; Max-Age=-9223372036854775808");
        assert!(jar.cookies.is_empty());
        jar.set_from_header(&url, &url, &format!("big={}", "x".repeat(5000)));
        for i in 0..500 {
            jar.set_from_header(&url, &url, &format!("c{i}=1"));
        }
        assert_eq!(jar.cookies.len(), MAX_PER_DOMAIN);
        assert_eq!(jar.cookies.last().unwrap().name, "c499");
    }

    #[test]
    fn scripts_see_and_set_only_non_http_only_cookies() {
        let mut jar = CookieJar::default();
        let page = u("https://shop.example.com/cart");
        jar.set_from_header(&page, &page, "session=secret; HttpOnly; Path=/");
        jar.set_from_header(&page, &page, "theme=dark; Path=/");
        assert_eq!(jar.script_cookies(&page), "theme=dark");
        jar.set_from_script(&page, "consent=yes; path=/");
        jar.set_from_script(&page, "session=stolen; path=/");
        jar.set_from_script(&page, "evil=1; HttpOnly");
        assert_eq!(jar.script_cookies(&page), "theme=dark; consent=yes");
        assert_eq!(jar.header_for(&page, &page).unwrap(), "session=secret; theme=dark; consent=yes");
        // Expiring from script deletes.
        jar.set_from_script(&page, "theme=; max-age=0; path=/");
        assert_eq!(jar.script_cookies(&page), "consent=yes");
    }

    #[test]
    fn domain_and_path_matching() {
        let mut jar = CookieJar::default();
        let page = u("https://www.example.com/a/b");
        jar.set_from_header(&page, &page, "sid=1; Domain=example.com; Path=/");
        jar.set_from_header(&page, &page, "local=2");
        assert_eq!(jar.header_for(&u("https://api.example.com/x"), &page).as_deref(), Some("sid=1"));
        assert_eq!(jar.header_for(&u("https://www.example.com/a/c"), &page).as_deref(), Some("sid=1; local=2"));
        assert_eq!(jar.header_for(&u("https://www.example.com/z"), &page).as_deref(), Some("sid=1"));
    }

    #[test]
    fn rejects_foreign_domains_and_insecure_secure_cookies() {
        let mut jar = CookieJar::default();
        let page = u("https://example.com/");
        jar.set_from_header(&page, &page, "x=1; Domain=evil.com");
        jar.set_from_header(&u("http://example.com/"), &page, "y=1; Secure");
        assert!(jar.is_empty());
    }

    #[test]
    fn partitioned_by_top_level_site() {
        let mut jar = CookieJar::default();
        let tracker = u("https://tracker.net/pixel");
        jar.set_from_header(&tracker, &u("https://news.com/"), "id=42; SameSite=None; Secure");
        assert!(jar.header_for(&tracker, &u("https://news.com/")).is_some());
        assert!(jar.header_for(&tracker, &u("https://shop.com/")).is_none());
    }

    #[test]
    fn max_age_zero_deletes() {
        let mut jar = CookieJar::default();
        let page = u("https://example.com/");
        jar.set_from_header(&page, &page, "a=1");
        jar.set_from_header(&page, &page, "a=1; Max-Age=0");
        assert!(jar.is_empty());
    }

    #[test]
    fn frame_script_cookies_are_partitioned_by_the_top_level_site() {
        let mut jar = CookieJar::default();
        let widget = u("https://widget.example/frame");
        let (a, b) = (u("https://a.test/"), u("https://b.test/"));
        jar.set_from_script_in(&widget, &a, "id=1; SameSite=None; Secure");
        assert_eq!(jar.script_cookies_in(&widget, &a), "id=1");
        // The same frame inside another site doesn't see it, nor does the widget itself.
        assert_eq!(jar.script_cookies_in(&widget, &b), "");
        assert_eq!(jar.script_cookies(&widget), "");
    }
}
