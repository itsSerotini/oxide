//! `localStorage`: per-origin key/value storage, kept by the browser and persisted in
//! the profile (`Local Storage.db`).
//!
//! - **Keys:** an origin's storage is partitioned by the top-level site it's shown in
//!   ([`StorageKey`]), as Firefox and Chrome do, so a third-party frame can't use it to
//!   follow the user across sites. Opaque origins (`data:`, sandboxed documents) get no
//!   persistent storage: their renderer keeps it in memory.
//! - **Renderers** get a snapshot of their origin's items when they start and answer
//!   reads from it, synchronously. Their writes come back as [`StorageOp`]s, which the
//!   broker applies here for the origin *it* knows the page has (a renderer never names
//!   one).
//! - **Quota:** 5 Mi UTF-16 code units of keys and values per origin; a write that would
//!   exceed it is refused (the renderer also checks, to throw `QuotaExceededError`).
//! - **Other tabs** of the same origin and partition learn about each change (the page
//!   gets a `storage` event) through the subscriptions brokers register.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::{Arc, Mutex};

use oxide_net::schema::{self, Migration, SchemaError};
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use url::Url;

/// Per-origin quota, in UTF-16 code units of keys plus values.
pub const QUOTA: usize = 5 * 1024 * 1024;

const MIGRATIONS: &[Migration] = &[
    Migration::Sql(
        "CREATE TABLE items (
         partition TEXT NOT NULL, origin TEXT NOT NULL, key TEXT NOT NULL, value TEXT NOT NULL,
         seq INTEGER NOT NULL,
         PRIMARY KEY (partition, origin, key)
     );",
    ),
    // v2: when each was set. Of the ones there were nobody knows: they count as from now on.
    Migration::Sql(
        "ALTER TABLE items ADD COLUMN set_at INTEGER NOT NULL DEFAULT 0;
         UPDATE items SET set_at = CAST(strftime('%s', 'now') AS INTEGER) * 1000;",
    ),
];

/// Whose storage: an origin, inside a top-level site.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct StorageKey {
    pub partition: String,
    pub origin: String,
}

impl StorageKey {
    /// The storage of a page at `url` shown in the top-level page at `top`; `None` for
    /// opaque origins.
    pub fn for_page(url: &Url, top: &Url) -> Option<Self> {
        let origin = url.origin();
        if !origin.is_tuple() {
            return None;
        }
        Some(StorageKey { partition: oxide_net::cookies::site_of(top), origin: origin.ascii_serialization() })
    }

    /// Whether it goes when what `site` keeps does: it is that site's, or within its pages.
    pub fn is_of(&self, site: &str) -> bool {
        self.partition == site || Url::parse(&self.origin).is_ok_and(|u| oxide_net::cookies::site_of(&u) == site)
    }
}

/// A change a page makes to its `localStorage`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum StorageOp {
    Set(String, String),
    Remove(String),
    Clear,
}

/// A change other pages of the origin hear about (`storage` events): the key (`None`
/// for `clear()`), its old and new values, and the URL of the page that made it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StorageChange {
    pub key: Option<String>,
    pub old: Option<String>,
    pub new: Option<String>,
    pub url: String,
}

/// UTF-16 length, the unit web storage quotas count in.
pub fn units(s: &str) -> usize {
    s.encode_utf16().count()
}

type Listener = Box<dyn Fn(StorageChange) + Send>;

#[derive(Default)]
struct Inner {
    conn: Option<Connection>,
    /// Items per storage, in insertion order (loaded on first use).
    cache: HashMap<StorageKey, Vec<(String, String)>>,
    listeners: Vec<(u64, StorageKey, Listener)>,
    next_seq: i64,
    /// When each changed last, if there is no store to say so.
    set_at: HashMap<StorageKey, i64>,
}

/// Every origin's `localStorage`. Shared by the loader and all brokers.
#[derive(Default)]
pub struct LocalStorage {
    inner: Mutex<Inner>,
}

impl LocalStorage {
    /// Storage persisted at `path` (memory only for `None`, or if the file can't be used).
    pub fn open(path: Option<&Path>) -> Arc<Self> {
        let conn = path.and_then(|path| {
            let r = (|| -> Result<Connection, SchemaError> {
                if let Some(dir) = path.parent() {
                    let _ = std::fs::create_dir_all(dir);
                }
                let mut conn = Connection::open(path)?;
                conn.execute_batch("PRAGMA journal_mode = WAL; PRAGMA secure_delete = ON;")?;
                schema::migrate(&mut conn, "Local Storage.db", MIGRATIONS)?;
                Ok(conn)
            })();
            r.map_err(|e| tracing::warn!(path = %path.display(), error = %e, "local storage unavailable; it won't persist")).ok()
        });
        let next_seq =
            conn.as_ref().and_then(|c| c.query_row("SELECT COALESCE(MAX(seq), 0) + 1 FROM items", [], |r| r.get(0)).ok()).unwrap_or(1);
        Arc::new(LocalStorage { inner: Mutex::new(Inner { conn, next_seq, ..Default::default() }) })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The items of `key`'s storage, in insertion order.
    pub fn items(&self, key: &StorageKey) -> Vec<(String, String)> {
        let mut inner = self.lock();
        load(&mut inner, key).clone()
    }

    /// Applies a page's change. `from` is the subscriber that made it (it isn't told
    /// about its own change) and `url` the page's URL. Returns false if it would exceed
    /// the quota (nothing changes then).
    pub fn apply(&self, key: &StorageKey, op: StorageOp, from: u64, url: &str) -> bool {
        let mut inner = self.lock();
        let seq = inner.next_seq;
        inner.next_seq += 1;
        let items = load(&mut inner, key);
        let change = match op {
            StorageOp::Set(k, v) => {
                let old = items.iter().position(|(ik, _)| *ik == k);
                let used: usize = items.iter().map(|(a, b)| units(a) + units(b)).sum();
                let freed = old.map_or(0, |i| units(&items[i].0) + units(&items[i].1));
                if used - freed + units(&k) + units(&v) > QUOTA {
                    return false;
                }
                let old_value = match old {
                    Some(i) if items[i].1 == v => return true,
                    Some(i) => Some(std::mem::replace(&mut items[i].1, v.clone())),
                    None => {
                        items.push((k.clone(), v.clone()));
                        None
                    }
                };
                if let Some(c) = &inner.conn {
                    let _ = c.execute(
                        "INSERT INTO items (partition, origin, key, value, seq, set_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                         ON CONFLICT (partition, origin, key) DO UPDATE SET value = excluded.value, set_at = excluded.set_at",
                        rusqlite::params![key.partition, key.origin, k, v, seq, crate::profile::now_ms()],
                    );
                } else {
                    inner.set_at.insert(key.clone(), crate::profile::now_ms());
                }
                StorageChange { key: Some(k), old: old_value, new: Some(v), url: url.to_string() }
            }
            StorageOp::Remove(k) => {
                let Some(i) = items.iter().position(|(ik, _)| *ik == k) else { return true };
                let (_, old) = items.remove(i);
                if let Some(c) = &inner.conn {
                    let _ = c.execute(
                        "DELETE FROM items WHERE partition = ?1 AND origin = ?2 AND key = ?3",
                        rusqlite::params![key.partition, key.origin, k],
                    );
                }
                StorageChange { key: Some(k), old: Some(old), new: None, url: url.to_string() }
            }
            StorageOp::Clear => {
                if items.is_empty() {
                    return true;
                }
                items.clear();
                if let Some(c) = &inner.conn {
                    let _ =
                        c.execute("DELETE FROM items WHERE partition = ?1 AND origin = ?2", rusqlite::params![key.partition, key.origin]);
                }
                StorageChange { key: None, old: None, new: None, url: url.to_string() }
            }
        };
        for (id, k, listener) in &inner.listeners {
            if *id != from && k == key {
                listener(change.clone());
            }
        }
        true
    }

    /// Tells `listener` about changes other pages make to `key`'s storage, until
    /// [`LocalStorage::unsubscribe`] with the same `id`.
    pub fn subscribe(&self, id: u64, key: StorageKey, listener: Listener) {
        self.lock().listeners.push((id, key, listener));
    }

    pub fn unsubscribe(&self, id: u64) {
        self.lock().listeners.retain(|(i, _, _)| *i != id);
    }

    /// Deletes every origin's storage ("Clear browsing data").
    pub fn clear_all(&self) {
        let mut inner = self.lock();
        inner.cache.clear();
        if let Some(c) = &inner.conn {
            if let Err(e) = c.execute("DELETE FROM items", []) {
                tracing::warn!(error = %e, "couldn't clear the local storage");
            }
            schema::settle(c);
        }
        inner.cleared(|_| true);
    }

    /// Deletes the storage of every origin that set something in it at or after `since`: all
    /// of it, as half of what a site keeps may be worse than nothing.
    pub fn clear_since(&self, since: std::time::SystemTime) {
        let since = since.duration_since(std::time::SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64);
        let mut inner = self.lock();
        let inner = &mut *inner;
        match &inner.conn {
            Some(c) => {
                let clear = || -> rusqlite::Result<HashSet<StorageKey>> {
                    let tx = c.unchecked_transaction()?;
                    let mut stmt = tx.prepare("SELECT DISTINCT partition, origin FROM items WHERE set_at >= ?1")?;
                    let keys = stmt.query_map([since], |r| Ok(StorageKey { partition: r.get(0)?, origin: r.get(1)? }))?;
                    let keys = keys.collect::<rusqlite::Result<HashSet<_>>>()?;
                    for k in &keys {
                        tx.execute("DELETE FROM items WHERE partition = ?1 AND origin = ?2", [&k.partition, &k.origin])?;
                    }
                    drop(stmt);
                    tx.commit()?;
                    Ok(keys)
                };
                let keys = clear().inspect_err(|e| tracing::warn!(error = %e, "couldn't clear the local storage")).unwrap_or_default();
                schema::settle(c);
                // Read again as it is needed.
                inner.cache.clear();
                inner.cleared(|k| keys.contains(k));
            }
            None => {
                let set_at = std::mem::take(&mut inner.set_at);
                let gone = |k: &StorageKey| set_at.get(k).is_some_and(|&t| t >= since);
                inner.cache.retain(|k, _| !gone(k));
                inner.cleared(gone);
                inner.set_at = set_at;
            }
        }
    }

    /// Deletes what a site has, and what others have within its pages.
    pub fn clear_site(&self, site: &str) {
        let mut inner = self.lock();
        let inner = &mut *inner;
        if let Some(c) = &inner.conn {
            let clear = || -> rusqlite::Result<()> {
                let tx = c.unchecked_transaction()?;
                let mut stmt = tx.prepare("SELECT DISTINCT partition, origin FROM items")?;
                let keys = stmt.query_map([], |r| Ok(StorageKey { partition: r.get(0)?, origin: r.get(1)? }))?;
                for k in keys.collect::<rusqlite::Result<Vec<_>>>()?.iter().filter(|k| k.is_of(site)) {
                    tx.execute("DELETE FROM items WHERE partition = ?1 AND origin = ?2", [&k.partition, &k.origin])?;
                }
                drop(stmt);
                tx.commit()
            };
            if let Err(e) = clear() {
                tracing::warn!(error = %e, "couldn't clear the local storage of a site");
            }
            schema::settle(c);
        }
        inner.cache.retain(|k, _| !k.is_of(site));
        inner.cleared(|k| k.is_of(site));
    }

    /// Another window has deleted some of it: what is there is read again.
    pub fn read_again(&self) {
        let mut inner = self.lock();
        let inner = &mut *inner;
        if inner.conn.is_none() {
            return;
        }
        let had = std::mem::take(&mut inner.cache);
        let open: HashSet<StorageKey> = inner.listeners.iter().map(|l| l.1.clone()).collect();
        for key in open {
            let now = load(inner, &key).clone();
            // Whether something is gone that its pages know. (If it was never read here, they
            // may know anything.)
            let gone = had.get(&key).is_none_or(|had| had.iter().any(|item| !now.contains(item)));
            if !gone {
                continue;
            }
            inner.cleared(|k| *k == key);
            // They may have set something since.
            for (_, _, tell) in inner.listeners.iter().filter(|l| l.1 == key) {
                for (k, v) in &now {
                    tell(StorageChange { key: Some(k.clone()), old: None, new: Some(v.clone()), url: String::new() });
                }
            }
        }
    }
}

impl Inner {
    /// Pages that are open hear that their storage is empty now.
    fn cleared(&self, which: impl Fn(&StorageKey) -> bool) {
        for (_, _, tell) in self.listeners.iter().filter(|(_, k, _)| which(k)) {
            tell(StorageChange { key: None, old: None, new: None, url: String::new() });
        }
    }
}

fn load<'a>(inner: &'a mut Inner, key: &StorageKey) -> &'a mut Vec<(String, String)> {
    if !inner.cache.contains_key(key) {
        let mut items = Vec::new();
        if let Some(c) = &inner.conn
            && let Ok(mut stmt) = c.prepare("SELECT key, value FROM items WHERE partition = ?1 AND origin = ?2 ORDER BY seq")
            && let Ok(rows) = stmt.query_map(rusqlite::params![key.partition, key.origin], |r| Ok((r.get(0)?, r.get(1)?)))
        {
            items = rows.flatten().collect();
        }
        inner.cache.insert(key.clone(), items);
    }
    inner.cache.get_mut(key).expect("just inserted")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(origin: &str, top: &str) -> StorageKey {
        StorageKey::for_page(&Url::parse(origin).unwrap(), &Url::parse(top).unwrap()).unwrap()
    }

    #[test]
    fn one_site_can_be_cleared() {
        let dir = std::env::temp_dir().join(format!("oxide-ls-site-{}", std::process::id()));
        for path in [None, Some(dir.join("Local Storage.db"))] {
            let s = LocalStorage::open(path.as_deref());
            let of = [
                key("https://a.test/", "https://a.test/"),
                key("https://x.a.test/", "https://b.test/"),
                key("https://b.test/", "https://a.test/"),
                key("https://b.test/", "https://b.test/"),
            ];
            for k in &of {
                assert!(s.apply(k, StorageOp::Set("k".into(), "1".into()), 0, "u"));
            }
            s.clear_site("a.test");
            assert_eq!(of.each_ref().map(|k| s.items(k).len()), [0, 0, 0, 1]);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn items_persist_per_origin_and_partition() {
        let dir = std::env::temp_dir().join(format!("oxide-ls-{}", std::process::id()));
        let path = dir.join("Local Storage.db");
        let _ = std::fs::remove_file(&path);
        let a = key("https://a.test/x", "https://a.test/");
        let framed = key("https://a.test/x", "https://other.test/");
        {
            let s = LocalStorage::open(Some(&path));
            assert!(s.apply(&a, StorageOp::Set("k".into(), "1".into()), 0, "u"));
            assert!(s.apply(&a, StorageOp::Set("j".into(), "2".into()), 0, "u"));
            assert!(s.apply(&a, StorageOp::Set("k".into(), "3".into()), 0, "u"));
            assert!(s.apply(&framed, StorageOp::Set("k".into(), "f".into()), 0, "u"));
            assert!(s.apply(&a, StorageOp::Remove("j".into()), 0, "u"));
        }
        let s = LocalStorage::open(Some(&path));
        assert_eq!(s.items(&a), [("k".to_string(), "3".to_string())], "kept across runs");
        assert_eq!(s.items(&framed), [("k".to_string(), "f".to_string())], "a frame on another site has its own");
        assert!(s.items(&key("https://b.test/", "https://a.test/")).is_empty());
        assert_eq!(StorageKey::for_page(&Url::parse("data:text/html,x").unwrap(), &Url::parse("https://a.test/").unwrap()), None);
        s.clear_all();
        assert!(LocalStorage::open(Some(&path)).items(&a).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn storage_of_a_time_can_be_cleared() {
        use std::time::{Duration, SystemTime};
        let dir = std::env::temp_dir().join(format!("oxide-storage-time-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("Local Storage.db");
        let (a, b) = (key("https://a.test/", "https://a.test/"), key("https://b.test/", "https://b.test/"));
        for path in [Some(path.as_path()), None] {
            let s = LocalStorage::open(path);
            for (k, name) in [(&a, "one"), (&a, "two"), (&b, "one")] {
                s.apply(k, StorageOp::Set(name.into(), "1".into()), 0, "");
            }
            if let Some(c) = &s.lock().conn {
                c.execute("UPDATE items SET set_at = 5 WHERE partition = 'b.test' OR key = 'one'", []).unwrap();
            }
            s.lock().set_at.insert(b.clone(), 5);
            // Pages that are open hear of theirs.
            let heard = Arc::new(Mutex::new(Vec::new()));
            for (id, k) in [(1, &a), (2, &b)] {
                let heard = heard.clone();
                s.subscribe(id, k.clone(), Box::new(move |c| heard.lock().unwrap().push((id, c.key))));
            }
            s.clear_since(SystemTime::now() - Duration::from_secs(60));
            assert_eq!((s.items(&a).len(), s.items(&b).len()), (0, 1));
            assert_eq!(*heard.lock().unwrap(), [(1, None)]);
            // And if it was another window that did it.
            if let Some(path) = path {
                LocalStorage::open(Some(path)).clear_all();
                s.read_again();
                assert_eq!((s.items(&b).len(), heard.lock().unwrap().split_off(1)), (0, vec![(2, None)]), "one had nothing any more");
                // What was set since stays, and a page that is open has just that.
                s.apply(&b, StorageOp::Set("old".into(), "1".into()), 0, "");
                let other = LocalStorage::open(Some(path));
                other.clear_all();
                other.apply(&b, StorageOp::Set("new".into(), "2".into()), 0, "");
                heard.lock().unwrap().clear();
                s.read_again();
                assert_eq!(*heard.lock().unwrap(), [(2, None), (2, Some("new".into()))]);
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn quota_and_change_notifications() {
        let s = LocalStorage::open(None);
        let a = key("https://a.test/", "https://a.test/");
        let heard = Arc::new(Mutex::new(Vec::new()));
        let h = heard.clone();
        s.subscribe(2, a.clone(), Box::new(move |c| h.lock().unwrap().push(c)));
        assert!(s.apply(&a, StorageOp::Set("k".into(), "v".into()), 1, "https://a.test/p"));
        assert!(s.apply(&a, StorageOp::Set("own".into(), "x".into()), 2, "https://a.test/q"));
        assert!(!s.apply(&a, StorageOp::Set("big".into(), "x".repeat(QUOTA)), 1, "https://a.test/p"), "over quota");
        assert!(s.apply(&a, StorageOp::Clear, 1, "https://a.test/p"));
        let heard = heard.lock().unwrap();
        assert_eq!(heard.len(), 2, "not its own change, nor the refused one");
        assert_eq!(heard[0], StorageChange { key: Some("k".into()), old: None, new: Some("v".into()), url: "https://a.test/p".into() });
        assert_eq!(heard[1].key, None);
    }
}
