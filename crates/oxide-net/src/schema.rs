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

use rusqlite::{Connection, TransactionBehavior};

#[derive(Debug, thiserror::Error)]
pub enum SchemaError {
    #[error(transparent)]
    Sqlite(#[from] rusqlite::Error),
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
    let supported = u32::try_from(migrations.len()).expect("migration count fits in u32");
    let found = version(conn)?;
    if found > supported {
        return Err(SchemaError::TooNew { db, found, supported });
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

#[cfg(test)]
mod tests {
    use super::*;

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
