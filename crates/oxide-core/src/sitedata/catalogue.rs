//! Which databases there are, whose they are and how much they take: `index.db`, which all
//! windows of a profile share.

use std::path::{Path, PathBuf};
use std::time::Duration;

use oxide_js::idb::IdbKind;
use oxide_net::schema::{self, Migration, SchemaError};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};

use crate::profile::now_ms;
use crate::storage::StorageKey;

const MIGRATIONS: &[Migration] = &[Migration::Sql(
    "CREATE TABLE databases (id INTEGER PRIMARY KEY AUTOINCREMENT, partition TEXT NOT NULL, origin TEXT NOT NULL,
         kind INTEGER NOT NULL, name TEXT NOT NULL, version INTEGER NOT NULL DEFAULT 0, size INTEGER NOT NULL DEFAULT 0,
         changed INTEGER NOT NULL, used INTEGER NOT NULL, doomed INTEGER NOT NULL DEFAULT 0);
     CREATE UNIQUE INDEX databases_by_name ON databases (partition, origin, kind, name) WHERE doomed = 0;
     CREATE TABLE asks (db INTEGER PRIMARY KEY, old INTEGER NOT NULL, new INTEGER, at INTEGER NOT NULL);
     CREATE TABLE peers (id INTEGER PRIMARY KEY);",
)];

/// An ask is older than this only if who asked is gone.
const ASKED: i64 = 24 * 60 * 60 * 1000;

/// A database, by what its page calls it.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(super) struct Name {
    pub key: StorageKey,
    pub kind: IdbKind,
    pub name: String,
}

/// Someone in another window wants a database for themselves: to change its version from
/// `old` to `new`, or to delete it (`None`).
pub(super) struct Wanted {
    pub db: i64,
    pub old: u64,
    pub new: Option<u64>,
    pub at: i64,
}

/// Which data is to go.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Which {
    All,
    /// Databases that changed since then (ms since 1970).
    Since(i64),
    /// What this site keeps, and what others keep within its pages.
    Site(String),
}

pub(super) struct Catalogue {
    conn: Connection,
    pub dir: PathBuf,
}

fn kind(k: IdbKind) -> i64 {
    match k {
        IdbKind::Database => 0,
        IdbKind::Cache => 1,
    }
}

impl Catalogue {
    pub fn open(dir: &Path) -> Result<Self, SchemaError> {
        let memory = super::file::in_memory(dir);
        if !memory {
            let _ = std::fs::create_dir_all(dir);
        }
        let mut conn = if memory { Connection::open_in_memory()? } else { Connection::open(dir.join("index.db"))? };
        conn.busy_timeout(Duration::from_secs(5))?;
        // (It says which sites were visited: what is deleted leaves the file.)
        conn.execute_batch(
            "PRAGMA journal_mode = WAL; PRAGMA synchronous = NORMAL; PRAGMA secure_delete = ON; PRAGMA temp_store = MEMORY;",
        )?;
        schema::migrate(&mut conn, "index.db", MIGRATIONS)?;
        Ok(Self { conn, dir: dir.to_path_buf() })
    }

    pub fn path(&self, id: i64, ending: &str) -> PathBuf {
        self.dir.join(format!("{id}.{ending}"))
    }

    pub fn find(&self, n: &Name) -> rusqlite::Result<Option<i64>> {
        self.conn
            .prepare_cached("SELECT id FROM databases WHERE partition = ?1 AND origin = ?2 AND kind = ?3 AND name = ?4 AND doomed = 0")?
            .query_row(params![n.key.partition, n.key.origin, kind(n.kind), n.name], |r| r.get(0))
            .optional()
    }

    /// The database called this, which there is from now on. `None` if the site has too many.
    pub fn find_or_add(&mut self, n: &Name, most: i64) -> rusqlite::Result<Option<i64>> {
        if let Some(id) = self.find(n)? {
            self.conn.execute("UPDATE databases SET used = ?2 WHERE id = ?1", params![id, now_ms()])?;
            return Ok(Some(id));
        }
        // (Two windows may both see that there is none: the second takes the first's.)
        let tx = self.conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let count: i64 =
            tx.query_row("SELECT COUNT(*) FROM databases WHERE partition = ?1 AND doomed = 0", [&n.key.partition], |r| r.get(0))?;
        if count >= most {
            return Ok(None);
        }
        tx.execute(
            "INSERT OR IGNORE INTO databases (partition, origin, kind, name, changed, used) VALUES (?1, ?2, ?3, ?4, ?5, ?5)",
            params![n.key.partition, n.key.origin, kind(n.kind), n.name, now_ms()],
        )?;
        tx.commit()?;
        self.find(n)
    }

    /// The databases of an origin, with their versions.
    pub fn list(&self, key: &StorageKey) -> rusqlite::Result<Vec<(String, u64)>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT name, version FROM databases WHERE partition = ?1 AND origin = ?2 AND kind = 0 AND doomed = 0 AND version > 0 ORDER BY name",
        )?;
        let all = stmt.query_map([&key.partition, &key.origin], |r| Ok((r.get(0)?, r.get::<_, i64>(1)? as u64)))?;
        all.collect()
    }

    /// Bytes an origin keeps.
    pub fn used_by(&self, key: &StorageKey) -> rusqlite::Result<u64> {
        let sum = "SELECT COALESCE(SUM(size), 0) FROM databases WHERE partition = ?1 AND origin = ?2 AND doomed = 0";
        self.conn.prepare_cached(sum)?.query_row([&key.partition, &key.origin], |r| r.get::<_, i64>(0)).map(|n| n.max(0) as u64)
    }

    /// Bytes everything within a top site takes, and everything there is.
    pub fn used(&self, partition: &str) -> rusqlite::Result<(u64, u64)> {
        // (What is to go is still there until it isn't.)
        let sum = "SELECT COALESCE(SUM(size) FILTER (WHERE partition = ?1), 0), COALESCE(SUM(size), 0) FROM databases";
        self.conn
            .prepare_cached(sum)?
            .query_row([partition], |r| Ok((r.get::<_, i64>(0)?.max(0) as u64, r.get::<_, i64>(1)?.max(0) as u64)))
    }

    /// Bytes of all that isn't about to go.
    pub fn kept(&self) -> rusqlite::Result<u64> {
        let sum = "SELECT COALESCE(SUM(size), 0) FROM databases WHERE doomed = 0";
        self.conn.prepare_cached(sum)?.query_row([], |r| r.get::<_, i64>(0)).map(|n| n.max(0) as u64)
    }

    /// A page is about to write to it.
    pub fn changes(&self, id: i64) -> rusqlite::Result<()> {
        self.conn.prepare_cached("UPDATE databases SET changed = ?2, used = ?2 WHERE id = ?1")?.execute(params![id, now_ms()]).map(|_| ())
    }

    pub fn is_now(&self, id: i64, version: u64, size: u64) -> rusqlite::Result<()> {
        let set = "UPDATE databases SET version = ?2, size = ?3 WHERE id = ?1";
        self.conn.prepare_cached(set)?.execute(params![id, version as i64, size as i64]).map(|_| ())
    }

    /// The top sites whose data was used longest ago come first.
    pub fn oldest_sites(&self) -> rusqlite::Result<Vec<(String, u64)>> {
        let mut stmt =
            self.conn.prepare("SELECT partition, SUM(size) FROM databases WHERE doomed = 0 GROUP BY partition ORDER BY MAX(used)")?;
        let all = stmt.query_map([], |r| Ok((r.get(0)?, r.get::<_, i64>(1)?.max(0) as u64)))?;
        all.collect()
    }

    /// From now on nobody finds them. Their files go once nobody uses them.
    pub fn doom(&self, which: &Which) -> rusqlite::Result<()> {
        match which {
            Which::All => self.conn.execute("UPDATE databases SET doomed = 1", []),
            Which::Since(t) => self.conn.execute("UPDATE databases SET doomed = 1 WHERE changed >= ?1", [t]),
            Which::Site(site) => {
                let mut stmt = self.conn.prepare("SELECT id, partition, origin FROM databases")?;
                let all = stmt.query_map([], |r| Ok((r.get(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?)))?;
                for (id, partition, origin) in all.collect::<Result<Vec<_>, _>>()? {
                    if (StorageKey { partition, origin }).is_of(site) {
                        self.doom_one(id)?;
                    }
                }
                return Ok(());
            }
        }
        .map(|_| ())
    }

    /// What is kept within a top-level site.
    pub fn doom_partition(&self, partition: &str) -> rusqlite::Result<()> {
        self.conn.execute("UPDATE databases SET doomed = 1 WHERE partition = ?1", [partition]).map(|_| ())
    }

    pub fn doom_one(&self, id: i64) -> rusqlite::Result<()> {
        self.conn.execute("UPDATE databases SET doomed = 1 WHERE id = ?1", [id]).map(|_| ())
    }

    pub fn doomed(&self) -> rusqlite::Result<Vec<i64>> {
        self.conn.prepare_cached("SELECT id FROM databases WHERE doomed = 1")?.query_map([], |r| r.get(0))?.collect()
    }

    /// Its files are gone.
    pub fn forget(&self, id: i64) -> rusqlite::Result<()> {
        self.conn.execute("DELETE FROM asks WHERE db = ?1", [id])?;
        self.conn.execute("DELETE FROM databases WHERE id = ?1", [id])?;
        Ok(())
    }

    /// What was deleted leaves the file.
    pub fn settle(&self) {
        schema::settle(&self.conn);
    }

    pub fn ask(&self, db: i64, old: u64, new: Option<u64>) -> rusqlite::Result<()> {
        let set = "INSERT OR REPLACE INTO asks (db, old, new, at) VALUES (?1, ?2, ?3, ?4)";
        self.conn.execute(set, params![db, old as i64, new.map(|n| n as i64), now_ms()]).map(|_| ())
    }

    pub fn asked(&self, db: i64) -> rusqlite::Result<()> {
        self.conn.execute("DELETE FROM asks WHERE db = ?1", [db]).map(|_| ())
    }

    pub fn wanted(&self) -> rusqlite::Result<Vec<Wanted>> {
        let mut stmt = self.conn.prepare_cached("SELECT db, old, new, at FROM asks WHERE at > ?1")?;
        let all = stmt.query_map([now_ms() - ASKED], |r| {
            Ok(Wanted { db: r.get(0)?, old: r.get::<_, i64>(1)? as u64, new: r.get::<_, Option<i64>>(2)?.map(|n| n as u64), at: r.get(3)? })
        })?;
        all.collect()
    }

    pub fn arrive(&self, me: i64) -> rusqlite::Result<()> {
        self.conn.execute("INSERT OR IGNORE INTO peers VALUES (?1)", [me]).map(|_| ())
    }

    pub fn leave(&self, me: i64) {
        let _ = self.conn.execute("DELETE FROM peers WHERE id = ?1", [me]);
    }

    /// Has other windows look at what is new here.
    pub fn wake_peers(&self, me: i64) {
        let all = self
            .conn
            .prepare("SELECT id FROM peers WHERE id <> ?1")
            .and_then(|mut s| s.query_map([me], |r| r.get::<_, i64>(0))?.collect::<Result<Vec<_>, _>>());
        for id in all.unwrap_or_default() {
            if !crate::windows::nudge::wake(&self.dir, id) {
                let _ = self.conn.execute("DELETE FROM peers WHERE id = ?1", [id]);
            }
        }
    }
}
