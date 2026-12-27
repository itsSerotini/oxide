//! One database of a site: a SQLite file, and what its transactions do in it.
//!
//! Everything here runs on the service's threads and may take its time; `stop` ends it when
//! nobody waits for it any more.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use oxide_js::Blob;
use oxide_js::idb::*;
use oxide_net::schema::{self, Migration, SchemaError};
use rusqlite::{Connection, ErrorCode, OptionalExtension, params};

const MIGRATIONS: &[Migration] = &[Migration::Sql(
    "CREATE TABLE meta (version INTEGER NOT NULL);
     INSERT INTO meta VALUES (0);
     CREATE TABLE stores (id INTEGER PRIMARY KEY, name TEXT NOT NULL, key_path TEXT NOT NULL, auto INTEGER NOT NULL,
         next INTEGER NOT NULL DEFAULT 1);
     CREATE TABLE indexes (id INTEGER PRIMARY KEY, store INTEGER NOT NULL, name TEXT NOT NULL, key_path TEXT NOT NULL,
         uniq INTEGER NOT NULL, multi INTEGER NOT NULL);
     CREATE TABLE records (id INTEGER PRIMARY KEY, store INTEGER NOT NULL, key BLOB NOT NULL, value BLOB NOT NULL);
     CREATE UNIQUE INDEX records_by_key ON records (store, key);
     CREATE TABLE entries (idx INTEGER NOT NULL, key BLOB NOT NULL, pk BLOB NOT NULL, record INTEGER NOT NULL,
         PRIMARY KEY (idx, key, pk)) WITHOUT ROWID;
     CREATE INDEX entries_by_record ON entries (record);",
)];

/// The most one answer carries. (The browser stops a renderer that is too far behind.)
const MAX_ANSWER: usize = 96 << 20;
/// What an answer carries if fewer records will do.
const SOME: usize = 1 << 20;
/// The last number a store makes up, after which it has none left.
const LAST_KEY: i64 = 1 << 53;
/// Stores and indexes of a database, and how long their names and key paths are together.
const MAX_PARTS: i64 = 2000;
const MAX_NAMES: usize = 4 << 20;
/// Sorts after every key.
const AFTER_ALL: &[u8] = &[0xff];

type Outcome<T> = Result<T, IdbError>;

/// What went wrong, as the page hears it.
pub(super) fn error(e: &rusqlite::Error) -> IdbError {
    match e.sqlite_error_code() {
        Some(ErrorCode::DiskFull) => IdbError::new("QuotaExceededError", "The site has no more room for its data."),
        Some(ErrorCode::OperationInterrupted) => IdbError::new("AbortError", "The transaction was aborted."),
        Some(ErrorCode::TooBig) => IdbError::new("DataError", "The value is too large."),
        _ => {
            tracing::warn!(error = %e, "a site's database failed");
            IdbError::new("UnknownError", "The database could not be read or written.")
        }
    }
}

fn sql<T>(r: rusqlite::Result<T>) -> Outcome<T> {
    r.map_err(|e| error(&e))
}

/// What begins like this is no folder, but in memory.
const MEMORY: &str = ":oxide-memory-";

/// Each database there, held open: SQLite forgets it with its last connection.
static HELD: Mutex<BTreeMap<PathBuf, Connection>> = Mutex::new(BTreeMap::new());

/// The place of databases that are never written to the disk.
pub(super) fn memory_folder(n: u64) -> PathBuf {
    PathBuf::from(format!("{MEMORY}{n}"))
}

pub(super) fn in_memory(path: &Path) -> bool {
    path.components().next().is_some_and(|c| c.as_os_str().to_str().is_some_and(|c| c.starts_with(MEMORY)))
}

/// Forgets every database of such a place.
pub(super) fn forget_memory(dir: &Path) {
    let mut held = HELD.lock().unwrap_or_else(|e| e.into_inner());
    held.retain(|p, _| !p.starts_with(dir));
}

/// Deletes a file, or what is in memory in place of one.
pub(super) fn remove(path: &Path) -> std::io::Result<()> {
    if !in_memory(path) {
        return std::fs::remove_file(path);
    }
    HELD.lock().unwrap_or_else(|e| e.into_inner()).remove(path);
    Ok(())
}

/// Every connection to one path has the same database.
fn open_in_memory(path: &Path) -> rusqlite::Result<Connection> {
    let name: String = path.to_string_lossy().chars().map(|c| if c.is_ascii_alphanumeric() || c == '.' { c } else { '-' }).collect();
    let connect = || Connection::open(format!("file:/{name}?vfs=memdb"));
    let mut held = HELD.lock().unwrap_or_else(|e| e.into_inner());
    if !held.contains_key(path) {
        held.insert(path.to_path_buf(), connect()?);
    }
    connect()
}

/// Opens the file, and makes it what it should be if it is new.
pub(super) fn open(path: &Path) -> Result<Connection, SchemaError> {
    if in_memory(path) {
        let mut conn = open_in_memory(path)?;
        conn.busy_timeout(Duration::from_secs(5))?;
        // (Nor does SQLite use files of its own beside it.)
        conn.execute_batch("PRAGMA journal_mode = MEMORY; PRAGMA temp_store = MEMORY;")?;
        schema::migrate(&mut conn, "a site's database", MIGRATIONS)?;
        conn.set_prepared_statement_cache_capacity(64);
        return Ok(conn);
    }
    let mut conn = Connection::open(path)?;
    conn.busy_timeout(Duration::from_secs(5))?;
    // (Pages of a site's file are given back only as the file is deleted.)
    conn.execute_batch("PRAGMA journal_mode = WAL; PRAGMA synchronous = NORMAL; PRAGMA journal_size_limit = 4194304;")?;
    schema::migrate(&mut conn, "a site's database", MIGRATIONS)?;
    conn.set_prepared_statement_cache_capacity(64);
    Ok(conn)
}

/// Whether the file itself is broken, not what was asked of it.
pub(super) fn is_broken(e: &SchemaError) -> bool {
    matches!(e, SchemaError::Sqlite(e) if matches!(e.sqlite_error_code(), Some(ErrorCode::NotADatabase | ErrorCode::DatabaseCorrupt)))
}

pub(super) fn read_schema(conn: &Connection) -> rusqlite::Result<Schema> {
    let version: i64 = conn.query_row("SELECT version FROM meta", [], |r| r.get(0))?;
    let mut stmt = conn.prepare("SELECT id, name, key_path, auto FROM stores ORDER BY id")?;
    let stores = stmt.query_map([], |r| {
        Ok(StoreInfo { id: r.get::<_, i64>(0)? as u64, name: r.get(1)?, key_path: r.get(2)?, auto: r.get(3)?, indexes: Vec::new() })
    })?;
    let mut stores = stores.collect::<Result<Vec<_>, _>>()?;
    let mut stmt = conn.prepare("SELECT store, id, name, key_path, uniq, multi FROM indexes ORDER BY id")?;
    let mut rows = stmt.query([])?;
    while let Some(r) = rows.next()? {
        let store = r.get::<_, i64>(0)? as u64;
        if let Some(s) = stores.iter_mut().find(|s| s.id == store) {
            let id = r.get::<_, i64>(1)? as u64;
            s.indexes.push(IndexInfo { id, name: r.get(2)?, key_path: r.get(3)?, unique: r.get(4)?, multi: r.get(5)? });
        }
    }
    Ok(Schema { version: version as u64, stores })
}

/// How a transaction begins.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Mode {
    Read,
    Write {
        strict: bool,
    },
    /// To this version.
    Upgrade(u64),
}

/// Begins a transaction. `Ok(false)`: another window is writing just now.
pub(super) fn begin(conn: &Connection, mode: Mode) -> rusqlite::Result<bool> {
    if mode == Mode::Read {
        // (What is read first decides which state it sees.)
        conn.execute_batch("PRAGMA query_only = ON; BEGIN;")?;
        return conn.query_row("SELECT version FROM meta", [], |r| r.get::<_, i64>(0)).map(|_| true);
    }
    let strict = matches!(mode, Mode::Write { strict: true });
    conn.execute_batch(if strict { "PRAGMA synchronous = FULL;" } else { "PRAGMA synchronous = NORMAL;" })?;
    conn.execute_batch("PRAGMA query_only = OFF;")?;
    conn.busy_timeout(Duration::ZERO)?;
    let begun = conn.execute_batch("BEGIN IMMEDIATE");
    conn.busy_timeout(Duration::from_secs(5))?;
    match begun {
        Err(e) if matches!(e.sqlite_error_code(), Some(ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked)) => return Ok(false),
        r => r?,
    }
    if let Mode::Upgrade(to) = mode {
        conn.execute("UPDATE meta SET version = ?1", [to as i64])?;
    }
    Ok(true)
}

/// Ends when `stop` is set, in the middle of a long statement too.
pub(super) fn watch(conn: &mut Connection, stop: Arc<AtomicBool>) {
    let _ = conn.progress_handler(10_000, Some(move || stop.load(Ordering::Relaxed)));
}

/// How many bytes the database takes, with what the transaction has added.
pub(super) fn size(conn: &Connection) -> u64 {
    let pages: i64 = conn.prepare_cached("PRAGMA page_count").and_then(|mut s| s.query_row([], |r| r.get(0))).unwrap_or(0);
    pages.max(0) as u64 * PAGE
}

/// (SQLite's own choice, for as long as this has been called that.)
const PAGE: u64 = 4096;

/// How long the log beside the file is.
pub(super) fn log(conn: &Connection) -> u64 {
    let of = |p: &str| std::fs::metadata(format!("{p}-wal")).map_or(0, |m| m.len());
    conn.path().map_or(0, of)
}

/// Writes a log that is longer than `most` back, if no transaction keeps it.
pub(super) fn shorten_log(conn: &Connection, most: u64) {
    if log(conn) > most {
        let _ = conn.busy_timeout(Duration::ZERO);
        let _ = conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()));
        let _ = conn.busy_timeout(Duration::from_secs(5));
    }
}

/// Lets the database grow to so many bytes.
pub(super) fn limit(conn: &Connection, bytes: u64) {
    let pages = (bytes / PAGE).clamp(1, u64::from(u32::MAX - 2));
    let _ = conn.query_row(&format!("PRAGMA max_page_count = {pages}"), [], |_| Ok(()));
}

/// Whether what an operation says can be, in a transaction like this one.
pub(super) fn check(op: &IdbOp, write: bool, upgrade: bool, may: impl Fn(u64) -> bool) -> bool {
    let key = |k: &Blob| check_key(&k.0);
    let range = |r: &IdbRange| r.lower.as_ref().is_none_or(key) && r.upper.as_ref().is_none_or(key);
    match op {
        IdbOp::Put { store, key: k, indexes, .. } => {
            write
                && may(*store)
                && k.as_ref().is_none_or(key)
                && indexes.iter().flat_map(|(_, keys)| keys).all(|k| match k.hole {
                    None => key(&k.key),
                    Some(at) => fill(&k.key.0, at, &number_key(1.0)).is_some_and(|k| check_key(&k)),
                })
        }
        IdbOp::Delete { store, range: r } => write && may(*store) && range(r),
        IdbOp::Clear { store } => write && may(*store),
        IdbOp::Count { store, range: r, .. } => may(*store) && range(r),
        IdbOp::Scan(s) => {
            may(s.store)
                && range(&s.range)
                && s.after.as_ref().is_none_or(|(a, b)| key(a) && key(b))
                && s.to.as_ref().is_none_or(|(a, b)| key(a) && b.as_ref().is_none_or(key))
        }
        IdbOp::FillIndex { records, .. } => upgrade && records.iter().all(|(k, keys)| key(k) && keys.iter().all(key)),
        IdbOp::CreateStore { .. }
        | IdbOp::DeleteStore { .. }
        | IdbOp::RenameStore { .. }
        | IdbOp::CreateIndex { .. }
        | IdbOp::DeleteIndex { .. }
        | IdbOp::RenameIndex { .. } => upgrade,
    }
}

/// `key` with `what` in it at `at`.
fn fill(key: &[u8], at: u32, what: &[u8]) -> Option<Vec<u8>> {
    let (a, b) = key.split_at_checked(at as usize)?;
    Some([a, what, b].concat())
}

/// Does what a page asks within a transaction. What fails leaves nothing of it behind: the
/// page may go on, and keep the rest.
pub(super) fn run(conn: &Connection, op: IdbOp) -> Outcome<IdbResult> {
    if matches!(op, IdbOp::Count { .. } | IdbOp::Scan(_)) {
        return run_all(conn, op);
    }
    let step = |s: &str| conn.prepare_cached(s).and_then(|mut s| s.execute([]));
    sql(step("SAVEPOINT op"))?;
    let done = run_all(conn, op);
    // (Some errors have undone the whole transaction.)
    if done.is_err() && !conn.is_autocommit() {
        sql(step("ROLLBACK TO op"))?;
    }
    if !conn.is_autocommit() {
        sql(step("RELEASE op"))?;
    }
    done
}

/// Whether there is room for `parts` more stores or indexes, and so many bytes of names: a page
/// has to be told of all of them.
fn has_room(conn: &Connection, parts: i64, more: usize) -> Outcome<()> {
    let (n, bytes): (i64, i64) = sql(conn.query_row(
        "SELECT COUNT(*), COALESCE(SUM(LENGTH(CAST(name AS BLOB)) + LENGTH(CAST(key_path AS BLOB))), 0)
         FROM (SELECT name, key_path FROM stores UNION ALL SELECT name, key_path FROM indexes)",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    ))?;
    if n + parts > MAX_PARTS || bytes as usize + more > MAX_NAMES {
        return Err(IdbError::new("QuotaExceededError", "The database has too many stores and indexes."));
    }
    Ok(())
}

fn run_all(conn: &Connection, op: IdbOp) -> Outcome<IdbResult> {
    // (A transaction reads the stores it has said, and no index of another.)
    if let IdbOp::Count { store, index: Some(i), .. } | IdbOp::Scan(IdbScan { store, index: Some(i), .. }) = &op
        && sql(is_unique(conn, *store as i64, *i))?.is_none()
    {
        return Err(IdbError::new("DataError", "The store has no such index."));
    }
    match op {
        IdbOp::Put { store, key, value, add, indexes } => put(conn, store, key, value, add, indexes),
        IdbOp::Delete { store, range } => {
            let (lo, hi) = store_bounds(&range);
            let which = "FROM records WHERE store = ?1 AND key >= ?2 AND key < ?3";
            sql(conn
                .prepare_cached(&format!("DELETE FROM entries WHERE record IN (SELECT id {which})"))
                .and_then(|mut s| s.execute(params![store as i64, lo, hi])))?;
            sql(conn.prepare_cached(&format!("DELETE {which}")).and_then(|mut s| s.execute(params![store as i64, lo, hi])))?;
            Ok(IdbResult::Nothing)
        }
        IdbOp::Clear { store } => {
            sql(clear(conn, store))?;
            Ok(IdbResult::Nothing)
        }
        IdbOp::Count { store, index, range } => {
            let n: i64 = sql(match index {
                None => {
                    let (lo, hi) = store_bounds(&range);
                    conn.prepare_cached("SELECT COUNT(*) FROM records WHERE store = ?1 AND key >= ?2 AND key < ?3")
                        .and_then(|mut s| s.query_row(params![store as i64, lo, hi], |r| r.get(0)))
                }
                Some(i) => {
                    let ((lo, lo2), (hi, hi2)) = index_bounds(&range);
                    conn.prepare_cached("SELECT COUNT(*) FROM entries WHERE idx = ?1 AND (key, pk) >= (?2, ?3) AND (key, pk) < (?4, ?5)")
                        .and_then(|mut s| s.query_row(params![i as i64, lo, lo2, hi, hi2], |r| r.get(0)))
                }
            })?;
            Ok(IdbResult::Count(n as u64))
        }
        IdbOp::Scan(s) => {
            let whole = !s.some;
            let (records, more) = sql(scan(conn, &s))?;
            if more && whole {
                return Err(IdbError::new("UnknownError", "The result is too large to be read at once."));
            }
            Ok(IdbResult::Records { records, more })
        }
        IdbOp::CreateStore { id, name, key_path, auto } => {
            has_room(conn, 1, name.len() + key_path.len())?;
            let made = conn
                .execute("INSERT INTO stores (id, name, key_path, auto) VALUES (?1, ?2, ?3, ?4)", params![id as i64, name, key_path, auto]);
            sql(made).map(|_| IdbResult::Nothing)
        }
        IdbOp::DeleteStore { id } => {
            sql(clear(conn, id))?;
            sql(conn.execute("DELETE FROM indexes WHERE store = ?1", [id as i64]))?;
            sql(conn.execute("DELETE FROM stores WHERE id = ?1", [id as i64])).map(|_| IdbResult::Nothing)
        }
        IdbOp::RenameStore { id, name } => {
            has_room(conn, 0, name.len())?;
            sql(conn.execute("UPDATE stores SET name = ?2 WHERE id = ?1", params![id as i64, name])).map(|_| IdbResult::Nothing)
        }
        IdbOp::CreateIndex { store, id, name, key_path, unique, multi } => {
            has_room(conn, 1, name.len() + key_path.len())?;
            let made = conn.execute(
                "INSERT INTO indexes (id, store, name, key_path, uniq, multi) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![id as i64, store as i64, name, key_path, unique, multi],
            );
            sql(made).map(|_| IdbResult::Nothing)
        }
        IdbOp::DeleteIndex { id } => {
            sql(conn.execute("DELETE FROM entries WHERE idx = ?1", [id as i64]))?;
            sql(conn.execute("DELETE FROM indexes WHERE id = ?1", [id as i64])).map(|_| IdbResult::Nothing)
        }
        IdbOp::RenameIndex { id, name } => {
            has_room(conn, 0, name.len())?;
            sql(conn.execute("UPDATE indexes SET name = ?2 WHERE id = ?1", params![id as i64, name])).map(|_| IdbResult::Nothing)
        }
        IdbOp::FillIndex { index, records } => fill_index(conn, index, &records),
    }
}

fn clear(conn: &Connection, store: u64) -> rusqlite::Result<()> {
    let store = store as i64;
    conn.execute("DELETE FROM entries WHERE idx IN (SELECT id FROM indexes WHERE store = ?1)", [store])?;
    conn.execute("DELETE FROM records WHERE store = ?1", [store])?;
    Ok(())
}

fn taken(what: &str) -> IdbError {
    IdbError::new("ConstraintError", format!("There is a record with this key in {what} already."))
}

/// Whether an index of a store wants each key once. (`None`: the store has no such index.)
fn is_unique(conn: &Connection, store: i64, index: u64) -> rusqlite::Result<Option<bool>> {
    let mut stmt = conn.prepare_cached("SELECT uniq FROM indexes WHERE id = ?1 AND store = ?2")?;
    stmt.query_row([index as i64, store], |r| r.get(0)).optional()
}

/// The record that has `key` in an index, but not `mine`.
fn other_with(conn: &Connection, index: u64, key: &[u8], mine: i64) -> rusqlite::Result<bool> {
    conn.prepare_cached("SELECT EXISTS (SELECT 1 FROM entries WHERE idx = ?1 AND key = ?2 AND record <> ?3)")?
        .query_row(params![index as i64, key, mine], |r| r.get(0))
}

fn put(conn: &Connection, store: u64, key: Option<Blob>, value: Blob, add: bool, indexes: Vec<(u64, Vec<IndexKey>)>) -> Outcome<IdbResult> {
    let id = store as i64;
    let (auto, next): (bool, i64) = sql(conn
        .prepare_cached("SELECT auto, next FROM stores WHERE id = ?1")
        .and_then(|mut s| s.query_row([id], |r| Ok((r.get(0)?, r.get(1)?)))))?;
    let made = key.is_none();
    // (Set at the end: a request that fails has used no number.)
    let mut then = next;
    let key = match key {
        Some(k) => {
            // A number given by the page is one the store won't make up.
            if let Some(n) = key_number(&k.0).filter(|n| auto && *n >= next as f64) {
                then = (n.floor().min(LAST_KEY as f64) as i64) + 1;
            }
            k.0
        }
        None if !auto => return Err(IdbError::new("DataError", "The store needs a key.")),
        None if next > LAST_KEY => return Err(IdbError::new("ConstraintError", "The store has no more keys to give.")),
        None => {
            then = next + 1;
            number_key(next as f64)
        }
    };
    let old: Option<i64> = sql(conn
        .prepare_cached("SELECT id FROM records WHERE store = ?1 AND key = ?2")
        .and_then(|mut s| s.query_row(params![id, key], |r| r.get(0)).optional()))?;
    if add && old.is_some() {
        return Err(taken("the store"));
    }
    let mut entries: Vec<(i64, Vec<u8>)> = Vec::new();
    for (index, keys) in indexes {
        let Some(unique) = sql(is_unique(conn, id, index))? else {
            return Err(IdbError::new("DataError", "The store has no such index."));
        };
        for k in keys {
            let k = match k.hole {
                None => k.key.0,
                Some(at) if made => fill(&k.key.0, at, &key).ok_or_else(|| IdbError::new("DataError", "The key is no key."))?,
                Some(_) => return Err(IdbError::new("DataError", "The key is no key.")),
            };
            if unique && sql(other_with(conn, index, &k, old.unwrap_or(-1)))? {
                return Err(taken("an index"));
            }
            entries.push((index as i64, k));
        }
    }
    let record = match old {
        Some(record) => {
            sql(conn.prepare_cached("DELETE FROM entries WHERE record = ?1").and_then(|mut s| s.execute([record])))?;
            sql(conn.prepare_cached("UPDATE records SET value = ?2 WHERE id = ?1").and_then(|mut s| s.execute(params![record, value.0])))?;
            record
        }
        None => sql(conn
            .prepare_cached("INSERT INTO records (store, key, value) VALUES (?1, ?2, ?3)")
            .and_then(|mut s| s.insert(params![id, key, value.0])))?,
    };
    add_entries(conn, record, &key, entries.iter().map(|(i, k)| (*i, &k[..])))?;
    if then != next {
        sql(conn.prepare_cached("UPDATE stores SET next = ?2 WHERE id = ?1").and_then(|mut s| s.execute(params![id, then])))?;
    }
    Ok(IdbResult::Key(Blob(key)))
}

fn add_entries<'a>(conn: &Connection, record: i64, pk: &[u8], entries: impl Iterator<Item = (i64, &'a [u8])>) -> Outcome<()> {
    for (index, key) in entries {
        sql(conn
            .prepare_cached("INSERT OR IGNORE INTO entries (idx, key, pk, record) VALUES (?1, ?2, ?3, ?4)")
            .and_then(|mut s| s.execute(params![index, key, pk, record])))?;
    }
    Ok(())
}

fn fill_index(conn: &Connection, index: u64, records: &[(Blob, Vec<Blob>)]) -> Outcome<IdbResult> {
    let store: i64 = sql(conn.query_row("SELECT store FROM indexes WHERE id = ?1", [index as i64], |r| r.get(0)))?;
    let unique = sql(is_unique(conn, store, index))?.unwrap_or(false);
    for (pk, keys) in records {
        let record: Option<i64> = sql(conn
            .prepare_cached("SELECT id FROM records WHERE store = ?1 AND key = ?2")
            .and_then(|mut s| s.query_row(params![store, pk.0], |r| r.get(0)).optional()))?;
        let Some(record) = record else { continue };
        for k in keys {
            if unique && sql(other_with(conn, index, &k.0, record))? {
                return Err(taken("the new index"));
            }
        }
        add_entries(conn, record, &pk.0, keys.iter().map(|k| (index as i64, &k.0[..])))?;
    }
    Ok(IdbResult::Nothing)
}

/// The first key after this one.
fn next(key: &[u8]) -> Vec<u8> {
    [key, &[0]].concat()
}

/// From the first, up to and without the second.
fn store_bounds(r: &IdbRange) -> (Vec<u8>, Vec<u8>) {
    let lo = r.lower.as_ref().map_or(Vec::new(), |k| if r.lower_open { next(&k.0) } else { k.0.clone() });
    let hi = r.upper.as_ref().map_or(AFTER_ALL.to_vec(), |k| if r.upper_open { k.0.clone() } else { next(&k.0) });
    (lo, hi)
}

type Place = (Vec<u8>, Vec<u8>);

/// The same in an index, whose records sort by their key there and then by their own.
fn index_bounds(r: &IdbRange) -> (Place, Place) {
    let before = |k: &Blob| (k.0.clone(), Vec::new());
    let after = |k: &Blob| (k.0.clone(), AFTER_ALL.to_vec());
    let lo = r.lower.as_ref().map_or_else(Place::default, |k| if r.lower_open { after(k) } else { before(k) });
    let hi = r.upper.as_ref().map_or_else(|| (AFTER_ALL.to_vec(), Vec::new()), |k| if r.upper_open { before(k) } else { after(k) });
    (lo, hi)
}

/// The records asked for, and whether there are more than the answer has room for.
fn scan(conn: &Connection, s: &IdbScan) -> rusqlite::Result<(Vec<IdbRecord>, bool)> {
    let mut found = Found { records: Vec::new(), bytes: 0, skip: s.skip, limit: s.limit as usize, some: s.some };
    let values = s.want == IdbWant::Values;
    let order = if s.back { "DESC" } else { "ASC" };
    let Some(index) = s.index else {
        let (mut lo, mut hi) = store_bounds(&s.range);
        if let Some((k, _)) = &s.after {
            if s.back { hi = hi.min(k.0.clone()) } else { lo = lo.max(next(&k.0)) }
        }
        if let Some((k, _)) = &s.to {
            if s.back { hi = hi.min(next(&k.0)) } else { lo = lo.max(k.0.clone()) }
        }
        let what = if values { "key, value" } else { "key" };
        let mut stmt =
            conn.prepare_cached(&format!("SELECT {what} FROM records WHERE store = ?1 AND key >= ?2 AND key < ?3 ORDER BY key {order}"))?;
        let mut rows = stmt.query(params![s.store as i64, lo, hi])?;
        while let Some(r) = rows.next()? {
            if found.passes() {
                continue;
            }
            let key = Blob(r.get(0)?);
            let value = if values { Some(Blob(r.get(1)?)) } else { None };
            if !found.add(IdbRecord { primary: key.clone(), key, value }) {
                return Ok((found.records, found.limit > 0));
            }
        }
        return Ok((found.records, false));
    };
    let index = index as i64;
    let (mut lo, mut hi) = index_bounds(&s.range);
    if let Some((k, p)) = &s.after {
        match (s.back, s.unique) {
            (false, false) => lo = lo.max((k.0.clone(), next(&p.0))),
            (false, true) => lo = lo.max((k.0.clone(), AFTER_ALL.to_vec())),
            (true, false) => hi = hi.min((k.0.clone(), p.0.clone())),
            (true, true) => hi = hi.min((k.0.clone(), Vec::new())),
        }
    }
    if let Some((k, p)) = &s.to {
        if s.back {
            hi = hi.min((k.0.clone(), p.as_ref().map_or(AFTER_ALL.to_vec(), |p| next(&p.0))));
        } else {
            lo = lo.max((k.0.clone(), p.as_ref().map_or(Vec::new(), |p| p.0.clone())));
        }
    }
    let what = if values { "e.key, e.pk, r.value FROM entries e JOIN records r ON r.id = e.record" } else { "e.key, e.pk FROM entries e" };
    let of = "WHERE e.idx = ?1 AND (e.key, e.pk) >= (?2, ?3) AND (e.key, e.pk) < (?4, ?5)";
    let read = |r: &rusqlite::Row| {
        let value = if values { Some(Blob(r.get(2)?)) } else { None };
        Ok(IdbRecord { key: Blob(r.get(0)?), primary: Blob(r.get(1)?), value })
    };
    if !s.unique {
        let mut stmt = conn.prepare_cached(&format!("SELECT {what} {of} ORDER BY e.key {order}, e.pk {order}"))?;
        let mut rows = stmt.query(params![index, lo.0, lo.1, hi.0, hi.1])?;
        while let Some(r) = rows.next()? {
            if !found.passes() && !found.add(read(r)?) {
                return Ok((found.records, found.limit > 0));
            }
        }
        return Ok((found.records, false));
    }
    // One look for each key: the many records some have aren't gone through.
    let mut first = conn.prepare_cached(&format!("SELECT {what} {of} ORDER BY e.key, e.pk LIMIT 1"))?;
    let mut last = conn.prepare_cached(&format!("SELECT e.key FROM entries e {of} ORDER BY e.key DESC, e.pk DESC LIMIT 1"))?;
    loop {
        if s.back {
            let key: Option<Vec<u8>> = last.query_row(params![index, lo.0, lo.1, hi.0, hi.1], |r| r.get(0)).optional()?;
            let Some(key) = key else { return Ok((found.records, false)) };
            // Of the records with a key it is always the first one that counts.
            let r = first.query_row(params![index, key, [0u8; 0], key, AFTER_ALL], read)?;
            hi = (key, Vec::new());
            if !found.passes() && !found.add(r) {
                return Ok((found.records, found.limit > 0));
            }
        } else {
            let r = first.query_row(params![index, lo.0, lo.1, hi.0, hi.1], read).optional()?;
            let Some(r) = r else { return Ok((found.records, false)) };
            lo = (r.key.0.clone(), AFTER_ALL.to_vec());
            if !found.passes() && !found.add(r) {
                return Ok((found.records, found.limit > 0));
            }
        }
    }
}

/// Records on their way into an answer.
struct Found {
    records: Vec<IdbRecord>,
    bytes: usize,
    skip: u32,
    /// How many are still wanted.
    limit: usize,
    some: bool,
}

impl Found {
    /// Whether the next one is left out.
    fn passes(&mut self) -> bool {
        let passes = self.skip > 0;
        self.skip = self.skip.saturating_sub(1);
        passes
    }

    /// Takes one more. False if that is the end: there are enough (`limit` is 0 then), or
    /// there is no room for this one.
    fn add(&mut self, r: IdbRecord) -> bool {
        if self.limit == 0 {
            return false;
        }
        let size = r.key.0.len() + r.primary.0.len() + r.value.as_ref().map_or(0, |v| v.0.len()) + 32;
        let room = if self.some { SOME } else { MAX_ANSWER };
        if !self.records.is_empty() && self.bytes + size > room {
            return false;
        }
        self.bytes += size;
        self.records.push(r);
        self.limit -= 1;
        self.limit > 0
    }
}
