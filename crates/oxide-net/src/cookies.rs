//! Cookie jar with full partitioning: every cookie is keyed by the top-level site it was
//! set under, so a third party sees a different jar on every site (no cross-site tracking).
//! Honours `Domain`, `Path`, `Secure`, `HttpOnly`, `SameSite`, `Max-Age` and `Expires`.
//! Persistent cookies (those with an expiry) can be written through to SQLite
//! ([`CookieJar::open`]); session cookies live only in memory.

use std::collections::HashSet;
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
    // v3: when each was set, to clear those of a time. Of the ones there were nobody knows:
    // they count as from now on.
    Migration::Sql(
        "ALTER TABLE cookies ADD COLUMN set_at INTEGER NOT NULL DEFAULT 0;
         UPDATE cookies SET set_at = CAST(strftime('%s', 'now') AS INTEGER) * 1000;",
    ),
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
    /// Said nothing of `SameSite`: until then, forms of other sites get it too. Sign-ins
    /// that come back with a form need this, and other browsers allow it for as long.
    posts_until: Option<Instant>,
    /// Said nothing of `SameSite`.
    unsaid: bool,
    /// When it got this value (Unix ms).
    set_at: i64,
}

/// The document that asks for something, as cookies see it: `SameSite` ones go only to
/// requests that a site makes itself (RFC 6265bis §5.2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Asker {
    /// The page the user is on; keys the cookie partition.
    pub top: Url,
    /// The site of the document and of all those around it. Empty if they aren't of one:
    /// a frame of another site, and what is in it, make no requests as the page's own.
    pub site: String,
    /// The document itself, or the one it is a part of (`about:` ones). For the ad blocker,
    /// and for `Referer`.
    pub document: Url,
    /// How much of its address it tells.
    pub referrer: crate::Referrer,
}

impl Asker {
    /// The page of a tab.
    pub fn page(url: &Url) -> Self {
        Self { top: url.clone(), site: site_of(url), document: url.clone(), referrer: Default::default() }
    }

    /// What a request of its to `url` is.
    pub fn ask(&self, url: &Url) -> Ask {
        if is_site(&self.site, url) { Ask::SameSite } else { Ask::CrossSite }
    }
}

/// How the site a request goes to is asked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ask {
    /// By itself, or by the user.
    SameSite,
    /// By another site that takes the tab there (`form`: with a request that can change
    /// something there).
    Navigation { form: bool },
    /// By another site, for something in a page.
    CrossSite,
    /// By itself or by the user, but another site was asked first and led here: it, too, can
    /// have chosen what is asked for (`page`: the tab goes there, with a request that
    /// changes nothing).
    Led { page: bool },
}

impl Ask {
    /// A tab's document at `url`, asked for by a page of site `by` (`None`: the user).
    pub fn for_tab(by: Option<&str>, url: &Url, form: bool) -> Self {
        if by.is_none_or(|site| is_site(site, url)) { Ask::SameSite } else { Ask::Navigation { form } }
    }

    /// The same after the redirects `way`. (`page`: see [`Ask::Led`].)
    pub fn led_by(self, way: &[Url], url: &Url, page: bool) -> Self {
        let here = site_of(url);
        if self == Ask::SameSite && way.iter().any(|u| site_of(u) != here) { Ask::Led { page } } else { self }
    }

    fn gets(self, c: &StoredCookie, now: Instant) -> bool {
        match (self, c.same_site) {
            (Ask::SameSite, _) | (_, SameSite::None) => true,
            (Ask::Navigation { form }, SameSite::Lax) => !form || c.posts_until.is_some_and(|t| t > now),
            // Sign-ins and payments lead through other sites and back: they keep cookies that
            // don't say that this isn't wanted, as in Firefox. (Chrome gives them all.)
            (Ask::Led { page }, SameSite::Lax) => page || c.unsaid,
            _ => false,
        }
    }
}

fn is_site(site: &str, url: &Url) -> bool {
    !site.is_empty() && site == site_of(url)
}

/// What the store has for a cookie without `SameSite`. (An older Oxide reads it as `Lax`,
/// and wrote that.)
const UNSAID: &str = "";

/// How long a cookie without `SameSite` goes with other sites' forms.
const POSTS_FOR: Duration = Duration::from_secs(120);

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
    if is_ip(&host) {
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

fn is_ip(host: &str) -> bool {
    host.starts_with('[') || host.parse::<std::net::IpAddr>().is_ok()
}

/// Whether `host` is `domain` or below it. Nothing is below an IP address, though it may
/// look so (`10.0.0.1` and `0.0.1`).
fn domain_matches(host: &str, domain: &str) -> bool {
    host == domain || (!domain.is_empty() && !is_ip(host) && host.strip_suffix(domain).is_some_and(|h| h.ends_with('.')))
}

fn path_matches(req: &str, cookie: &str) -> bool {
    req == cookie || (req.starts_with(cookie) && (cookie.ends_with('/') || req[cookie.len()..].starts_with('/')))
}

impl CookieJar {
    /// Stores a `Set-Cookie` header received for `url` while browsing `top_level`.
    pub fn set_from_header(&mut self, url: &Url, top_level: &Url, ask: Ask, header: &str) {
        let Ok(c) = Cookie::parse(header.to_string()) else { return };
        let long = |s: Option<&str>| s.is_some_and(|s| s.len() > 1024);
        if c.name().len() + c.value().len() > MAX_COOKIE || long(c.path()) || long(c.domain()) {
            return;
        }
        let host = url.host_str().unwrap_or_default().to_ascii_lowercase();
        // A dot at the start says nothing (`domain` is without it); one at the end is a part
        // of the name (RFC 6265bis §5.6.3), which only a host that is written so has.
        let domain = c.domain().map(str::to_ascii_lowercase);
        let (domain, host_only) = match domain.filter(|d| !d.is_empty()) {
            Some(d) => {
                if is_ip(&host) || is_public_suffix(d.trim_end_matches('.')) {
                    // RFC 6265 §5.3 step 5: a public suffix is only allowed as the host
                    // itself, and then the cookie is host-only. So is an address.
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
        // Another site's page can't have one set that it wouldn't be sent.
        let same_site = c.same_site().unwrap_or(SameSite::Lax);
        if ask == Ask::CrossSite && same_site != SameSite::None {
            return;
        }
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
        let mut stored = StoredCookie {
            name: c.name().to_string(),
            value: c.value().to_string(),
            domain,
            host_only,
            path: c.path().map_or_else(|| default_path(url), str::to_string),
            secure,
            http_only: c.http_only().unwrap_or(false),
            same_site,
            expires,
            partition: site_of(top_level),
            posts_until: c.same_site().is_none().then(|| Instant::now() + POSTS_FOR),
            unsaid: c.same_site().is_none(),
            set_at: crate::cache::unix_ms(std::time::SystemTime::now()),
        };
        let replaced = |o: &StoredCookie| {
            o.name == stored.name && o.domain == stored.domain && o.path == stored.path && o.partition == stored.partition
        };
        if let Some(i) = self.cookies.iter().position(replaced) {
            let old = self.cookies.remove(i);
            // Sent again as it was, it is no newer.
            if old.value == stored.value {
                stored.set_at = old.set_at;
            }
            if stored.posts_until.is_some() && old.same_site == stored.same_site && old.value == stored.value {
                stored.posts_until = old.posts_until;
            }
        }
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
            conn.execute_batch("PRAGMA journal_mode = WAL; PRAGMA secure_delete = ON;")?;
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
        if let Ok(mut stmt) = conn
            .prepare("SELECT name, value, domain, host_only, path, secure, http_only, same_site, expires, partition, set_at FROM cookies")
            && let Ok(rows) = stmt.query_map([], |r| {
                let same_site: String = r.get(7)?;
                Ok(StoredCookie {
                    name: r.get(0)?,
                    value: r.get(1)?,
                    domain: r.get(2)?,
                    host_only: r.get(3)?,
                    path: r.get(4)?,
                    secure: r.get(5)?,
                    http_only: r.get(6)?,
                    same_site: match same_site.as_str() {
                        "Strict" => SameSite::Strict,
                        "None" => SameSite::None,
                        _ => SameSite::Lax,
                    },
                    expires: Some(instant_from_unix_ms(r.get(8)?)),
                    partition: r.get(9)?,
                    posts_until: None,
                    unsaid: same_site == UNSAID,
                    set_at: r.get(10)?,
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
            _ if c.unsaid => UNSAID,
            _ => "Lax",
        };
        let _ = conn.execute(
            "INSERT INTO cookies (name, value, domain, host_only, path, secure, http_only, same_site, expires, partition, set_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            rusqlite::params![
                c.name,
                c.value,
                c.domain,
                c.host_only,
                c.path,
                c.secure,
                c.http_only,
                same_site,
                exp_ms,
                c.partition,
                c.set_at
            ],
        );
    }

    /// Removes every cookie (memory and disk).
    pub fn clear(&mut self) {
        self.cookies.clear();
        if let Some(conn) = &self.store {
            if let Err(e) = conn.execute("DELETE FROM cookies", []) {
                tracing::warn!(error = %e, "couldn't delete the cookies");
            }
            crate::schema::settle(conn);
        }
    }

    /// Forgets all, or those that were set at or after `since`, in memory alone.
    pub fn forget(&mut self, since: Option<std::time::SystemTime>) {
        let since = since.map_or(i64::MIN, crate::cache::unix_ms);
        self.cookies.retain(|c| c.set_at < since);
        // An older value of one that was set again, and then deleted, by another window.
        let Some(conn) = &self.store else { return };
        let there = || -> rusqlite::Result<HashSet<(String, String, String, String)>> {
            let mut stmt = conn.prepare("SELECT name, domain, path, partition FROM cookies")?;
            stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?.collect()
        };
        if let Ok(there) = there() {
            let key = |c: &StoredCookie| (c.name.clone(), c.domain.clone(), c.path.clone(), c.partition.clone());
            self.cookies.retain(|c| c.expires.is_none() || there.contains(&key(c)));
        }
    }

    /// Removes those that were set at or after `since` (memory and disk).
    pub fn clear_since(&mut self, since: std::time::SystemTime) {
        let since = crate::cache::unix_ms(since);
        self.cookies.retain(|c| c.set_at < since);
        if let Some(conn) = &self.store {
            if let Err(e) = conn.execute("DELETE FROM cookies WHERE set_at >= ?1", [since]) {
                tracing::warn!(error = %e, "couldn't delete the cookies");
            }
            crate::schema::settle(conn);
        }
    }

    /// Removes a site's cookies, and those others have within its pages (memory and disk).
    pub fn clear_site(&mut self, site: &str) {
        let of = |domain: &str, partition: &str| partition == site || site_of_host(domain.trim_start_matches('.')) == site;
        self.cookies.retain(|c| !of(&c.domain, &c.partition));
        let Some(conn) = &self.store else { return };
        // (Other windows may have set some that aren't in memory here.)
        let clear = || -> rusqlite::Result<()> {
            let tx = conn.unchecked_transaction()?;
            let mut stmt = tx.prepare("SELECT DISTINCT domain, partition FROM cookies")?;
            let all = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?.collect::<Result<Vec<_>, _>>()?;
            for (domain, partition) in all.iter().filter(|(d, p)| of(d, p)) {
                tx.execute("DELETE FROM cookies WHERE domain = ?1 AND partition = ?2", [domain, partition])?;
            }
            drop(stmt);
            tx.commit()
        };
        if let Err(e) = clear() {
            tracing::warn!(error = %e, "couldn't delete the cookies of a site");
        }
        crate::schema::settle(conn);
    }

    /// Forgets those cookies in memory alone.
    pub fn forget_site(&mut self, site: &str) {
        self.cookies.retain(|c| c.partition != site && site_of_host(c.domain.trim_start_matches('.')) != site);
    }

    /// The `Cookie` header value for a request to `url` made while browsing `top_level`.
    pub fn header_for(&mut self, url: &Url, top_level: &Url, ask: Ask) -> Option<String> {
        self.matching(url, top_level, ask, true)
    }

    /// `document.cookie` for the document `by` at `url`: like the request header, minus
    /// `HttpOnly` cookies.
    pub fn script_cookies(&mut self, url: &Url, by: &Asker) -> String {
        self.matching(url, &by.top, by.ask(url), false).unwrap_or_default()
    }

    /// `document.cookie = "…"` from the document `by` at `url`. Scripts can't create
    /// `HttpOnly` cookies or overwrite existing ones.
    pub fn set_from_script(&mut self, url: &Url, by: &Asker, value: &str) {
        let Ok(c) = Cookie::parse(value.to_string()) else { return };
        if c.http_only().unwrap_or(false) {
            return;
        }
        let partition = site_of(&by.top);
        let clobbers_http_only = self.cookies.iter().any(|o| {
            o.http_only && o.name == c.name() && o.partition == partition && domain_matches(url.host_str().unwrap_or_default(), &o.domain)
        });
        if !clobbers_http_only {
            self.set_from_header(url, &by.top, by.ask(url), value);
        }
    }

    fn matching(&mut self, url: &Url, top_level: &Url, ask: Ask, include_http_only: bool) -> Option<String> {
        let now = Instant::now();
        self.cookies.retain(|c| c.expires.is_none_or(|e| e > now));
        let host = url.host_str().unwrap_or_default().to_ascii_lowercase();
        let partition = site_of(top_level);
        let mut out = String::new();
        for c in &self.cookies {
            let host_ok = if c.host_only { host == c.domain } else { domain_matches(&host, &c.domain) };
            let ok = c.partition == partition
                && host_ok
                && path_matches(url.path(), &c.path)
                && (!c.secure || url.scheme() == "https")
                && ask.gets(c, now)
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

    /// The header of a request to `url` by the page at `top` itself.
    fn sent(jar: &mut CookieJar, url: &Url, top: &Url) -> Option<String> {
        jar.header_for(url, top, Asker::page(top).ask(url))
    }

    /// A header of the response to one.
    fn set(jar: &mut CookieJar, url: &Url, top: &Url, header: &str) {
        jar.set_from_header(url, top, Asker::page(top).ask(url), header);
    }

    #[test]
    fn same_site_cookies_go_by_who_asks() {
        let mut jar = CookieJar::default();
        let bank = u("https://bank.test/");
        for c in ["strict=1; SameSite=Strict", "lax=1; SameSite=Lax", "plain=1", "none=1; SameSite=None; Secure"] {
            set(&mut jar, &bank, &bank, c);
        }
        let all = Some("strict=1; lax=1; plain=1; none=1");
        // The user, the page, and its frames of the same site.
        assert_eq!(jar.header_for(&bank, &bank, Ask::for_tab(None, &bank, true)).as_deref(), all);
        assert_eq!(jar.header_for(&bank, &bank, Ask::for_tab(Some("bank.test"), &bank, true)).as_deref(), all);
        assert_eq!(sent(&mut jar, &u("https://bank.test/pay"), &bank).as_deref(), all);
        // A frame of another site in that page.
        let ad = Asker { site: String::new(), ..Asker::page(&bank) };
        assert_eq!(jar.header_for(&bank, &bank, ad.ask(&bank)).as_deref(), Some("none=1"));
        assert_eq!(jar.script_cookies(&bank, &ad), "none=1");
        // Another site's link, and its form.
        for by in ["ads.test", ""] {
            let link = Ask::for_tab(Some(by), &bank, false);
            assert_eq!(jar.header_for(&bank, &bank, link).as_deref(), Some("lax=1; plain=1; none=1"));
            let form = Ask::for_tab(Some(by), &bank, true);
            assert_eq!(jar.header_for(&bank, &bank, form).as_deref(), Some("plain=1; none=1"), "`plain` is new");
        }
        jar.cookies[2].posts_until = Some(Instant::now());
        set(&mut jar, &bank, &bank, "plain=1");
        let form = Ask::for_tab(Some("ads.test"), &bank, true);
        assert_eq!(jar.header_for(&bank, &bank, form).as_deref(), Some("none=1"), "set again as it was: no newer");
        // What others can't have sent, they can't have replaced.
        jar.set_from_header(&bank, &bank, ad.ask(&bank), "strict=2; Path=/");
        jar.set_from_script(&bank, &ad, "lax=; Max-Age=0; Path=/");
        assert_eq!(sent(&mut jar, &bank, &bank).as_deref(), Some("strict=1; lax=1; none=1; plain=1"));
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
        set(&mut jar, &a, &a, "id=a; Path=/");
        set(&mut jar, &b, &b, "id=b; Path=/");
        assert_eq!(sent(&mut jar, &a, &a).as_deref(), Some("id=a"));
        assert_eq!(sent(&mut jar, &b, &b).as_deref(), Some("id=b"));
        // Embedded in the other site, each gets that site's partition, which has nothing
        // for it.
        assert_eq!(sent(&mut jar, &a, &b), None);
    }

    #[test]
    fn cookies_for_a_public_suffix_are_rejected() {
        let mut jar = CookieJar::default();
        let page = u("https://www.bbc.co.uk/");
        set(&mut jar, &page, &page, "evil=1; Domain=co.uk; Path=/");
        set(&mut jar, &page, &page, "evil=2; Domain=.uk; Path=/");
        set(&mut jar, &page, &page, "ok=1; Domain=bbc.co.uk; Path=/");
        assert_eq!(sent(&mut jar, &page, &page).as_deref(), Some("ok=1"));
        let other = u("https://news.bbc.co.uk/");
        assert_eq!(sent(&mut jar, &other, &other).as_deref(), Some("ok=1"), "Domain=bbc.co.uk covers subdomains");
        let stranger = u("https://www.itv.co.uk/");
        assert_eq!(sent(&mut jar, &stranger, &stranger), None);
        // A host that is itself a public suffix may only set host-only cookies.
        let gh = u("https://github.io/");
        set(&mut jar, &gh, &gh, "x=1; Domain=github.io; Path=/");
        assert_eq!(sent(&mut jar, &gh, &gh).as_deref(), Some("x=1"));
        let alice = u("https://alice.github.io/");
        assert_eq!(sent(&mut jar, &alice, &gh), None, "not sent to subdomains");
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
        assert_eq!(sent(&mut jar, &bbc, &bbc).as_deref(), Some("bbc=1"));
        let ex = u("https://example.com/");
        assert_eq!(sent(&mut jar, &ex, &ex).as_deref(), Some("plain=1"));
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
            set(&mut jar, &page, &page, "keep=1; Max-Age=3600; Path=/; HttpOnly");
            set(&mut jar, &page, &page, "until=2; Expires=Wed, 01 Jan 2120 00:00:00 GMT; Path=/");
            set(&mut jar, &page, &page, "session=3; Path=/");
            set(&mut jar, &page, &page, "gone=4; Max-Age=3600; Path=/");
            set(&mut jar, &page, &page, "gone=; Max-Age=0; Path=/");
        }
        let mut jar = CookieJar::open(&db);
        assert_eq!(sent(&mut jar, &page, &page).unwrap(), "keep=1; until=2", "session and deleted cookies don't come back");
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
        assert_eq!(sent(&mut jar, &page, &page).as_deref(), Some("old=1"));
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
            set(&mut jar, &url, &url, &format!("a=1; {age}"));
            assert!(jar.cookies[0].expires.unwrap() <= Instant::now() + MAX_AGE, "{age}");
        }
        set(&mut jar, &url, &url, "a=1; Max-Age=-9223372036854775808");
        assert!(jar.cookies.is_empty());
        set(&mut jar, &url, &url, &format!("big={}", "x".repeat(5000)));
        for i in 0..500 {
            set(&mut jar, &url, &url, &format!("c{i}=1"));
        }
        assert_eq!(jar.cookies.len(), MAX_PER_DOMAIN);
        assert_eq!(jar.cookies.last().unwrap().name, "c499");
    }

    #[test]
    fn scripts_see_and_set_only_non_http_only_cookies() {
        let mut jar = CookieJar::default();
        let page = u("https://shop.example.com/cart");
        set(&mut jar, &page, &page, "session=secret; HttpOnly; Path=/");
        set(&mut jar, &page, &page, "theme=dark; Path=/");
        assert_eq!(jar.script_cookies(&page, &Asker::page(&page)), "theme=dark");
        jar.set_from_script(&page, &Asker::page(&page), "consent=yes; path=/");
        jar.set_from_script(&page, &Asker::page(&page), "session=stolen; path=/");
        jar.set_from_script(&page, &Asker::page(&page), "evil=1; HttpOnly");
        assert_eq!(jar.script_cookies(&page, &Asker::page(&page)), "theme=dark; consent=yes");
        assert_eq!(sent(&mut jar, &page, &page).unwrap(), "session=secret; theme=dark; consent=yes");
        // Expiring from script deletes.
        jar.set_from_script(&page, &Asker::page(&page), "theme=; max-age=0; path=/");
        assert_eq!(jar.script_cookies(&page, &Asker::page(&page)), "consent=yes");
    }

    #[test]
    fn domain_and_path_matching() {
        let mut jar = CookieJar::default();
        let page = u("https://www.example.com/a/b");
        set(&mut jar, &page, &page, "sid=1; Domain=example.com; Path=/");
        set(&mut jar, &page, &page, "local=2");
        assert_eq!(sent(&mut jar, &u("https://api.example.com/x"), &page).as_deref(), Some("sid=1"));
        assert_eq!(sent(&mut jar, &u("https://www.example.com/a/c"), &page).as_deref(), Some("sid=1; local=2"));
        assert_eq!(sent(&mut jar, &u("https://www.example.com/z"), &page).as_deref(), Some("sid=1"));
    }

    /// An address has no parts that other hosts share, and a dot at the end is another name.
    #[test]
    fn domains_that_are_none_are_rejected() {
        for (page, domain, sets) in [
            ("https://127.0.0.1/", "127.0.0.1", true),
            ("https://127.0.0.1/", "0.0.1", false),
            ("https://127.0.0.1/", "1", false),
            ("https://[::1]/", "[::1]", true),
            ("https://[::1]/", "1]", false),
            ("https://www.example.com/", "example.com.", false),
            ("https://www.example.com/", "..example.com", false),
            ("https://www.example.com/", ".example.com", true),
            ("https://www.example.com/", "", true),
            ("https://www.example.com/", ".", true),
            ("https://www.example.com./", "example.com.", true),
            ("https://www.example.com./", "example.com", false),
            ("https://www.example.com./", "com.", false),
        ] {
            let mut jar = CookieJar::default();
            set(&mut jar, &u(page), &u(page), &format!("a=1; Domain={domain}; Path=/"));
            assert_eq!(!jar.is_empty(), sets, "{page} {domain}");
            assert_eq!(sent(&mut jar, &u(page), &u(page)).is_some(), sets, "{page} {domain}");
        }
        // What an older Oxide kept for the end of an address isn't sent to others.
        assert!(!domain_matches("10.0.0.1", "0.0.1") && domain_matches("a.b.test", "b.test") && !domain_matches("ab.test", "b.test"));
    }

    /// Another site that was asked on the way may have chosen the request.
    #[test]
    fn a_way_over_other_sites_is_not_the_sites_own() {
        let (a, b) = (u("https://www.a.test/x"), u("https://b.test/"));
        let own = Ask::SameSite;
        assert_eq!(own.led_by(&[], &a, true), own);
        assert_eq!(own.led_by(&[u("http://a.test/"), u("https://m.a.test/")], &a, true), own);
        assert_eq!(own.led_by(&[a.clone(), b.clone()], &a, true), Ask::Led { page: true });
        assert_eq!(Ask::CrossSite.led_by(std::slice::from_ref(&b), &a, false), Ask::CrossSite);
        let mut jar = CookieJar::default();
        for c in ["strict=1; SameSite=Strict", "lax=1; SameSite=Lax", "unsaid=1", "none=1; SameSite=None; Secure"] {
            jar.set_from_header(&a, &a, own, c);
        }
        let mut get = |page: bool| jar.header_for(&a, &a, Ask::Led { page }).unwrap();
        assert_eq!(get(true), "lax=1; unsaid=1; none=1");
        assert_eq!(get(false), "unsaid=1; none=1");
    }

    #[test]
    fn rejects_foreign_domains_and_insecure_secure_cookies() {
        let mut jar = CookieJar::default();
        let page = u("https://example.com/");
        set(&mut jar, &page, &page, "x=1; Domain=evil.com");
        set(&mut jar, &u("http://example.com/"), &page, "y=1; Secure");
        assert!(jar.is_empty());
    }

    #[test]
    fn partitioned_by_top_level_site() {
        let mut jar = CookieJar::default();
        let tracker = u("https://tracker.net/pixel");
        set(&mut jar, &tracker, &u("https://news.com/"), "id=42; SameSite=None; Secure");
        assert!(sent(&mut jar, &tracker, &u("https://news.com/")).is_some());
        assert!(sent(&mut jar, &tracker, &u("https://shop.com/")).is_none());
    }

    #[test]
    fn those_of_a_time_can_be_cleared() {
        use std::time::SystemTime;
        let dir = std::env::temp_dir().join(format!("oxide-cookies-time-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("cookies.db");
        let u = Url::parse("https://a.test/").unwrap();
        let hour = |n: u64| SystemTime::now() - Duration::from_secs(n * 3600);
        {
            let mut jar = CookieJar::open(&path);
            for c in ["old=1; Max-Age=9999", "again=1; Max-Age=9999", "other=1; Max-Age=9999", "session=1"] {
                jar.set_from_header(&u, &u, Ask::SameSite, c);
            }
            let ago = crate::cache::unix_ms(hour(5));
            jar.cookies.iter_mut().for_each(|c| c.set_at = ago);
            jar.store.as_ref().unwrap().execute("UPDATE cookies SET set_at = ?1", [ago]).unwrap();
            // Sent again as it was; with another value; and a new one.
            for c in ["again=1; Max-Age=9999", "other=2; Max-Age=9999", "new=1; Max-Age=9999"] {
                jar.set_from_header(&u, &u, Ask::SameSite, c);
            }
            jar.clear_since(hour(1));
            assert_eq!(jar.header_for(&u, &u, Ask::SameSite).as_deref(), Some("old=1; session=1; again=1"));
        }
        let mut jar = CookieJar::open(&path);
        assert_eq!(jar.len(), 2);
        jar.clear_since(hour(6));
        assert!(jar.is_empty() && CookieJar::open(&path).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn one_site_can_be_forgotten() {
        let dir = std::env::temp_dir().join(format!("oxide-cookies-site-{}", std::process::id()));
        let path = dir.join("cookies.db");
        let (a, sub, b) = (u("https://a.test/"), u("https://x.a.test/"), u("https://b.test/"));
        let mut jar = CookieJar::open(&path);
        let mut other = CookieJar::open(&path);
        jar.set_from_header(&a, &a, Ask::SameSite, "own=1; Max-Age=9999");
        jar.set_from_header(&sub, &a, Ask::SameSite, "sub=1; Domain=a.test; Max-Age=9999");
        jar.set_from_header(&a, &b, Ask::CrossSite, "framed=1; Max-Age=9999; SameSite=None; Secure");
        jar.set_from_header(&b, &a, Ask::CrossSite, "within=1; Max-Age=9999; SameSite=None; Secure");
        jar.set_from_header(&b, &b, Ask::SameSite, "stays=1; Max-Age=9999");
        // Set by another window: this one doesn't know of it.
        other.set_from_header(&sub, &sub, Ask::SameSite, "unseen=1; Max-Age=9999");
        other.set_from_header(&b, &b, Ask::SameSite, "too=1; Max-Age=9999");
        jar.clear_site("a.test");
        assert_eq!((jar.len(), CookieJar::open(&path).len()), (1, 2));
        assert_eq!(jar.header_for(&b, &b, Ask::SameSite).as_deref(), Some("stays=1"));
        other.forget_site("a.test");
        assert_eq!(other.header_for(&b, &b, Ask::SameSite).as_deref(), Some("too=1"));
        assert_eq!(other.len(), 1);
        drop((jar, other));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn max_age_zero_deletes() {
        let mut jar = CookieJar::default();
        let page = u("https://example.com/");
        set(&mut jar, &page, &page, "a=1");
        set(&mut jar, &page, &page, "a=1; Max-Age=0");
        assert!(jar.is_empty());
    }

    #[test]
    fn frame_script_cookies_are_partitioned_by_the_top_level_site() {
        let inside = |top: &Url| Asker { site: String::new(), ..Asker::page(top) };
        let mut jar = CookieJar::default();
        let widget = u("https://widget.example/frame");
        let (a, b) = (u("https://a.test/"), u("https://b.test/"));
        jar.set_from_script(&widget, &inside(&a), "id=1; SameSite=None; Secure");
        assert_eq!(jar.script_cookies(&widget, &inside(&a)), "id=1");
        // The same frame inside another site doesn't see it, nor does the widget itself.
        assert_eq!(jar.script_cookies(&widget, &inside(&b)), "");
        assert_eq!(jar.script_cookies(&widget, &Asker::page(&widget)), "");
    }
}
