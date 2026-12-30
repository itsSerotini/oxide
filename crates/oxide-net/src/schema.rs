//! Versioned SQLite schemas for the profile databases (`browser.db`, `cookies.db`,
//! `Cache/http.db`).
//!
//! Each database keeps its schema version in `PRAGMA user_version`. A store passes its
//! ordered list of migrations to [`migrate`]: migration `i` (0-based) takes the database
//! from version `i` to version `i + 1`. Each migration runs in its own transaction
//! together with the version bump, so a failure leaves the database at the last
//! complete version.
//!
//! Rules for changing a schema:
//! - **Never edit a migration that has shipped.** Append a new one instead.
//! - Migration 1 is the schema the stores had before versioning existed. It uses
//!   `IF NOT EXISTS`, so profiles created before versioning (`user_version = 0`, tables
//!   present) pass through it unchanged.
//! - A database whose version is newer than this build knows is never touched:
//!   [`migrate`] returns [`SchemaError::TooNew`] and the caller falls back to memory, so
//!   an older build can't damage a profile written by a newer one.
//!
//! While a new version of Oxide is on trial ([`keep_copies`]) a database is copied before its
//! first migration, as `<name>.before`. The setup program puts the copies back if the version
//! has to go (`oxide_setup::install`), and they are removed once it has proved itself. What has
//! a format of its own inside a database or beside it needs a copy as well when that changes.

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use rusqlite::{Connection, ErrorCode, TransactionBehavior};

static KEEP: AtomicBool = AtomicBool::new(false);
static FAILED: AtomicBool = AtomicBool::new(false);

/// Whether databases are copied before they get a new form: a version of Oxide is on trial.
pub fn keep_copies(on: bool) {
    KEEP.store(on, Ordering::SeqCst);
}

/// Whether a database couldn't be opened since the trial began. A version that can't read the
/// user's profile hasn't proved itself.
pub fn failed_on_trial() -> bool {
    FAILED.load(Ordering::SeqCst)
}

#[derive(Debug, thiserror::Error)]
pub enum SchemaError {
    #[error(transparent)]
    Sqlite(#[from] rusqlite::Error),
    #[error("no copy of {db} can be kept: {why}")]
    NotKept { db: &'static str, why: String },
    #[error("{db} has schema version {found}, but this build only knows up to {supported}")]
    TooNew { db: &'static str, found: u32, supported: u32 },
}

/// The user has deleted something: it leaves the files at once, not only what they say. (The
/// journal still has it until it is emptied, which can wait if someone reads just now.)
pub fn settle(conn: &Connection) {
    let _ = conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()));
}

/// One step of a schema's history.
#[derive(Clone, Copy)]
pub enum Migration {
    /// SQL run as a batch.
    Sql(&'static str),
    /// Rust code, for changes SQL can't express (such as recomputing a column with a
    /// function only Rust has). Runs inside the migration's transaction.
    Code(fn(&Connection) -> rusqlite::Result<()>),
}

impl Migration {
    /// Runs the step on `conn` (without touching the version).
    pub fn apply(&self, conn: &Connection) -> rusqlite::Result<()> {
        match self {
            Migration::Sql(sql) => conn.execute_batch(sql),
            Migration::Code(f) => f(conn),
        }
    }
}

/// The schema version stored in the database.
pub fn version(conn: &Connection) -> rusqlite::Result<u32> {
    conn.query_row("PRAGMA user_version", [], |r| r.get(0))
}

/// Brings `conn` up to `migrations.len()`, applying the migrations it hasn't seen yet.
/// `db` names the database in errors and logs. Returns the final version.
///
/// Run connection-level pragmas such as `journal_mode` before calling this: they
/// can't run inside the migration transactions.
pub fn migrate(conn: &mut Connection, db: &'static str, migrations: &[Migration]) -> Result<u32, SchemaError> {
    let keep = KEEP.load(Ordering::SeqCst);
    let done = migrate_with(conn, db, migrations, keep);
    if keep && done.as_ref().is_err_and(|e| !was_so_before(e)) {
        FAILED.store(true, Ordering::SeqCst);
    }
    done
}

/// Whether a database is of no use to the version before either: it is damaged, or newer than
/// both. That says nothing about a version on trial, and must not keep the user from all later
/// ones.
pub fn was_so_before(e: &SchemaError) -> bool {
    match e {
        SchemaError::Sqlite(e) => was_damaged(e),
        SchemaError::TooNew { .. } => true,
        SchemaError::NotKept { .. } => false,
    }
}

pub fn was_damaged(e: &rusqlite::Error) -> bool {
    matches!(e.sqlite_error_code(), Some(ErrorCode::NotADatabase | ErrorCode::DatabaseCorrupt))
}

fn migrate_with(conn: &mut Connection, db: &'static str, migrations: &[Migration], keep: bool) -> Result<u32, SchemaError> {
    let supported = u32::try_from(migrations.len()).expect("migration count fits in u32");
    let found = version(conn)?;
    if found > supported {
        return Err(SchemaError::TooNew { db, found, supported });
    }
    if keep && found < supported {
        copy(conn, db, found).map_err(|why| SchemaError::NotKept { db, why })?;
    }
    let mut at = found;
    while at < supported {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        // (Another window may have begun at the same time, and been first.)
        at = version(&tx)?;
        let Some(step) = migrations.get(at as usize) else { break };
        let next = at + 1;
        step.apply(&tx)?;
        // PRAGMA arguments can't be bound as parameters; `next` is an integer.
        tx.execute_batch(&format!("PRAGMA user_version = {next}"))?;
        tx.commit()?;
        tracing::debug!(db, from = at, to = next, "schema migrated");
        at = next;
    }
    if at > supported {
        return Err(SchemaError::TooNew { db, found: at, supported });
    }
    Ok(supported)
}

/// Keeps the database as it is, in one step, unless there is a copy already: the oldest one
/// is what the version before knew. An empty copy says that there was no database, or none
/// worth a copy.
fn copy(conn: &Connection, db: &str, found: u32) -> Result<(), String> {
    let Some(path) = conn.path().filter(|p| !p.is_empty()) else { return Ok(()) };
    let kept = format!("{path}.before");
    if Path::new(&kept).exists() {
        return Ok(());
    }
    let part = format!("{kept}.part");
    let as_text = |e: &dyn std::fmt::Display| e.to_string();
    // (One window at a time. The lock is Windows' own: it goes with who has it.)
    let gate = std::fs::File::create(&part).map_err(|e| as_text(&e))?;
    gate.lock().map_err(|e| as_text(&e))?;
    if Path::new(&kept).exists() {
        drop(gate);
        let _ = std::fs::remove_file(&part);
        return Ok(());
    }
    let new = found == 0 && conn.query_row("SELECT count(*) FROM sqlite_master", [], |r| r.get::<_, i64>(0)).map_err(|e| as_text(&e))? == 0;
    let whole = format!("{kept}.{}.part", std::process::id());
    let _ = std::fs::remove_file(&whole);
    let made = (|| {
        if new || db == "Cache/http.db" {
            std::fs::File::create(&whole).map_err(|e| as_text(&e))?;
        } else {
            conn.execute("VACUUM INTO ?1", [&whole]).map_err(|e| as_text(&e))?;
            let there = Connection::open(&whole).and_then(|c| version(&c)).map_err(|e| as_text(&e))?;
            if there != found {
                // Another window has changed it just now, so there is a copy, or it needed none.
                return Err("it is being changed".into());
            }
        }
        std::fs::OpenOptions::new().write(true).open(&whole).and_then(|f| f.sync_all()).map_err(|e| as_text(&e))?;
        std::fs::rename(&whole, &kept).map_err(|e| as_text(&e))
    })();
    let _ = std::fs::remove_file(&whole);
    drop(gate);
    let _ = std::fs::remove_file(&part);
    made
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_was_damaged_before_says_nothing_of_a_new_version() {
        let p = std::env::temp_dir().join(format!("oxide-schema-damaged-{}.db", std::process::id()));
        std::fs::write(&p, [7; 9000]).unwrap();
        let e = migrate_with(&mut Connection::open(&p).unwrap(), "x.db", MIGRATIONS, true).unwrap_err();
        assert!(was_so_before(&e), "{e}");
        assert!(was_so_before(&SchemaError::TooNew { db: "x.db", found: 9, supported: 2 }));
        assert!(!was_so_before(&SchemaError::NotKept { db: "x.db", why: String::new() }));
        let mut c = Connection::open_in_memory().unwrap();
        let e = migrate_with(&mut c, "x.db", &[Migration::Sql("CREATE NONSENSE")], true).unwrap_err();
        assert!(!was_so_before(&e), "{e}");
        std::fs::remove_file(p).unwrap();
    }

    #[test]
    fn a_copy_is_kept_before_the_first_change() {
        let dir = std::env::temp_dir().join(format!("oxide-schema-kept-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let files = || {
            let mut all: Vec<_> = std::fs::read_dir(&dir).unwrap().map(|f| f.unwrap().file_name().into_string().unwrap()).collect();
            all.sort();
            all
        };
        let open = |name: &str| Connection::open(dir.join(name)).unwrap();
        // None is needed without a change.
        let mut c = open("a.db");
        c.execute_batch("PRAGMA journal_mode = WAL;").unwrap();
        migrate_with(&mut c, "a.db", &MIGRATIONS[..1], false).unwrap();
        c.execute("INSERT INTO t (a) VALUES (7)", []).unwrap();
        migrate_with(&mut c, "a.db", &MIGRATIONS[..1], true).unwrap();
        assert!(!files().iter().any(|f| f.contains("before")));
        // Several windows at once: one copy, of what was there.
        std::thread::scope(|s| {
            (0..6).for_each(|_| drop(s.spawn(|| migrate_with(&mut open("a.db"), "a.db", MIGRATIONS, true).unwrap())));
        });
        let kept = open("a.db.before");
        assert_eq!(version(&kept).unwrap(), 1);
        assert_eq!(kept.query_row("SELECT a FROM t", [], |r| r.get::<_, i64>(0)).unwrap(), 7);
        drop(kept);
        // The first copy stays through later changes.
        let more = [MIGRATIONS, &[Migration::Sql("CREATE TABLE u (x);")]].concat();
        assert_eq!(migrate_with(&mut c, "a.db", &more, true).unwrap(), 3);
        assert_eq!(version(&open("a.db.before")).unwrap(), 1);
        // There was none, or none worth it.
        migrate_with(&mut open("new.db"), "new.db", MIGRATIONS, true).unwrap();
        migrate_with(&mut open("http.db"), "Cache/http.db", &MIGRATIONS[..1], false).unwrap();
        migrate_with(&mut open("http.db"), "Cache/http.db", MIGRATIONS, true).unwrap();
        for f in ["new.db.before", "http.db.before"] {
            assert_eq!(std::fs::metadata(dir.join(f)).unwrap().len(), 0);
        }
        assert!(!files().iter().any(|f| f.ends_with(".part")), "{:?}", files());
        // Without a copy nothing changes.
        migrate_with(&mut open("b.db"), "b.db", &MIGRATIONS[..1], false).unwrap();
        std::fs::create_dir(dir.join("b.db.before.part")).unwrap();
        let e = migrate_with(&mut open("b.db"), "b.db", MIGRATIONS, true).unwrap_err();
        assert!(matches!(e, SchemaError::NotKept { .. }));
        assert_eq!(version(&open("b.db")).unwrap(), 1);
        drop(c);
        let _ = std::fs::remove_dir_all(&dir);
    }

    const MIGRATIONS: &[Migration] = &[
        Migration::Sql("CREATE TABLE IF NOT EXISTS t (a INTEGER NOT NULL);"),
        Migration::Sql("ALTER TABLE t ADD COLUMN b TEXT NOT NULL DEFAULT 'x';"),
    ];

    #[test]
    fn fresh_database_reaches_the_latest_version() {
        let mut conn = Connection::open_in_memory().unwrap();
        assert_eq!(migrate(&mut conn, "test.db", MIGRATIONS).unwrap(), 2);
        assert_eq!(version(&conn).unwrap(), 2);
        conn.execute("INSERT INTO t (a) VALUES (1)", []).unwrap();
        let b: String = conn.query_row("SELECT b FROM t", [], |r| r.get(0)).unwrap();
        assert_eq!(b, "x");
    }

    #[test]
    fn unversioned_database_keeps_its_rows() {
        let mut conn = Connection::open_in_memory().unwrap();
        // A store created before versioning: the v1 tables exist, user_version is 0.
        MIGRATIONS[0].apply(&conn).unwrap();
        conn.execute("INSERT INTO t (a) VALUES (7)", []).unwrap();
        assert_eq!(version(&conn).unwrap(), 0);

        migrate(&mut conn, "test.db", MIGRATIONS).unwrap();
        let (a, b): (i64, String) = conn.query_row("SELECT a, b FROM t", [], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
        assert_eq!((a, b.as_str()), (7, "x"));
    }

    #[test]
    fn windows_that_start_together_all_get_the_latest_version() {
        let path = std::env::temp_dir().join(format!("oxide-schema-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);
        Connection::open(&path).unwrap().execute_batch("PRAGMA journal_mode = WAL;").unwrap();
        let start = std::sync::Barrier::new(6);
        std::thread::scope(|s| {
            let open = || {
                let mut conn = Connection::open(&path).unwrap();
                start.wait();
                migrate(&mut conn, "test.db", MIGRATIONS).unwrap()
            };
            let all: Vec<_> = (0..6).map(|_| s.spawn(open)).collect();
            all.into_iter().for_each(|t| assert_eq!(t.join().unwrap(), 2));
        });
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn migrating_twice_is_a_no_op() {
        let mut conn = Connection::open_in_memory().unwrap();
        migrate(&mut conn, "test.db", MIGRATIONS).unwrap();
        assert_eq!(migrate(&mut conn, "test.db", MIGRATIONS).unwrap(), 2);
    }

    #[test]
    fn newer_database_is_refused_and_left_alone() {
        let mut conn = Connection::open_in_memory().unwrap();
        migrate(&mut conn, "test.db", MIGRATIONS).unwrap();
        conn.execute_batch("PRAGMA user_version = 9").unwrap();
        let err = migrate(&mut conn, "test.db", MIGRATIONS).unwrap_err();
        assert!(matches!(err, SchemaError::TooNew { found: 9, supported: 2, .. }), "{err}");
        assert_eq!(version(&conn).unwrap(), 9);
    }

    #[test]
    fn failed_migration_rolls_back_to_the_last_good_version() {
        let mut conn = Connection::open_in_memory().unwrap();
        let broken = [MIGRATIONS[0], Migration::Sql("CREATE TABLE u (x); THIS IS NOT SQL;")];
        assert!(migrate(&mut conn, "test.db", &broken).is_err());
        assert_eq!(version(&conn).unwrap(), 1);
        let u_exists: i64 = conn.query_row("SELECT count(*) FROM sqlite_master WHERE name = 'u'", [], |r| r.get(0)).unwrap();
        assert_eq!(u_exists, 0, "the half-applied migration was rolled back");
    }
}
