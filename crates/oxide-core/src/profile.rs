//! The user profile on disk: a folder holding `browser.db` (history, bookmarks, the
//! open session) plus the network stores (`cookies.db`, `Cache/http.db`, owned by
//! `oxide-net`).
//!
//! Location: `$OXIDE_PROFILE` if set, else `%LOCALAPPDATA%\Oxide\Profile` on Windows
//! and `$XDG_DATA_HOME/oxide/profile` (or `~/.local/share/oxide/profile`) elsewhere.

use std::path::{Path, PathBuf};
use std::time::SystemTime;

use oxide_net::resume::{Partial, Validator};
use oxide_net::schema::{self, Migration, SchemaError};
use rusqlite::{Connection, params};

use crate::bookmarks::{Bookmarks, Mark};
use crate::downloads::{Asked, DownloadId, Item, State};
use crate::session::{ProfileChange, Session, SessionGroup, SessionTab, SessionWorkspace};
use crate::windows::nudge::{self, Bell};
use crate::windows::{self, Held};
use crate::{Browser, GroupColor, HistoryEntry};

/// How many history entries are kept in memory for the palette (all stay on disk).
const HISTORY_IN_MEMORY: usize = 5000;

/// `browser.db` schema history; see [`oxide_net::schema`]. Append only.
pub(crate) const MIGRATIONS: &[Migration] = &[
    // v1: the schema before versioning.
    Migration::Sql(
        "CREATE TABLE IF NOT EXISTS history (
         url TEXT PRIMARY KEY, title TEXT NOT NULL, visits INTEGER NOT NULL, last_visit INTEGER NOT NULL
     );
     CREATE INDEX IF NOT EXISTS history_recent ON history(last_visit DESC);
     CREATE TABLE IF NOT EXISTS bookmarks (url TEXT PRIMARY KEY, title TEXT NOT NULL, added INTEGER NOT NULL);
     CREATE TABLE IF NOT EXISTS session_meta (key TEXT PRIMARY KEY, value INTEGER NOT NULL);
     CREATE TABLE IF NOT EXISTS session_workspaces (
         pos INTEGER PRIMARY KEY, name TEXT NOT NULL, active INTEGER, split INTEGER
     );
     CREATE TABLE IF NOT EXISTS session_groups (
         ws INTEGER NOT NULL, pos INTEGER NOT NULL, name TEXT NOT NULL, collapsed INTEGER NOT NULL,
         PRIMARY KEY (ws, pos)
     );
     -- ws = -1 for essentials. `history` is the back/forward list, newline-separated.
     CREATE TABLE IF NOT EXISTS session_tabs (
         ws INTEGER NOT NULL, pos INTEGER NOT NULL, title TEXT NOT NULL, history TEXT NOT NULL,
         cursor INTEGER NOT NULL, grp INTEGER, muted INTEGER NOT NULL,
         PRIMARY KEY (ws, pos)
     );",
    ),
    // v2: the list of downloads, newest first.
    Migration::Sql(
        "CREATE TABLE downloads (
         pos INTEGER PRIMARY KEY, name TEXT NOT NULL, origin TEXT NOT NULL, url TEXT NOT NULL, path TEXT,
         received INTEGER NOT NULL, total INTEGER, state TEXT NOT NULL, finished INTEGER
     );",
    ),
    // v3: what the user has set.
    Migration::Sql("CREATE TABLE settings (key TEXT PRIMARY KEY, value TEXT NOT NULL);"),
    // v4: who asked for a download. `who`: NULL if it isn't known, `user`, or `site` and which.
    Migration::Sql(
        "ALTER TABLE downloads ADD COLUMN who TEXT;
         ALTER TABLE downloads ADD COLUMN site TEXT;
         ALTER TABLE downloads ADD COLUMN top TEXT;",
    ),
    // v5: what the user has set for a site alone.
    Migration::Sql("CREATE TABLE site_settings (site TEXT NOT NULL, key TEXT NOT NULL, value TEXT NOT NULL, PRIMARY KEY (site, key));"),
    // v6: what is needed to go on with a file that came in part: which version of it, from
    // where, and how much of it is sure to be there.
    Migration::Sql(
        "ALTER TABLE downloads ADD COLUMN validator TEXT;
         ALTER TABLE downloads ADD COLUMN place TEXT;
         ALTER TABLE downloads ADD COLUMN have INTEGER;",
    ),
    // v7: every window has tabs and downloads of its own ([`crate::windows`]). Those there were
    // are window 1's. `inbox`: what windows tell each other.
    Migration::Sql(
        "CREATE TABLE windows (
             id INTEGER PRIMARY KEY AUTOINCREMENT, active_workspace INTEGER NOT NULL DEFAULT 0,
             saved INTEGER NOT NULL DEFAULT 0, used INTEGER NOT NULL DEFAULT 0, closed INTEGER, pid INTEGER
         );
         INSERT INTO windows (id, active_workspace)
             SELECT 1, COALESCE((SELECT value FROM session_meta WHERE key = 'active_workspace'), 0)
             WHERE EXISTS (SELECT 1 FROM session_workspaces);
         DROP TABLE session_meta;
         CREATE TABLE inbox (id INTEGER PRIMARY KEY AUTOINCREMENT, win INTEGER NOT NULL, what TEXT NOT NULL, url TEXT);

         ALTER TABLE session_workspaces RENAME TO old_workspaces;
         CREATE TABLE session_workspaces (
             win INTEGER NOT NULL, pos INTEGER NOT NULL, name TEXT NOT NULL, active INTEGER, split INTEGER, PRIMARY KEY (win, pos)
         );
         INSERT INTO session_workspaces SELECT 1, pos, name, active, split FROM old_workspaces;
         DROP TABLE old_workspaces;

         ALTER TABLE session_groups RENAME TO old_groups;
         CREATE TABLE session_groups (
             win INTEGER NOT NULL, ws INTEGER NOT NULL, pos INTEGER NOT NULL, name TEXT NOT NULL, collapsed INTEGER NOT NULL,
             PRIMARY KEY (win, ws, pos)
         );
         INSERT INTO session_groups SELECT 1, ws, pos, name, collapsed FROM old_groups;
         DROP TABLE old_groups;

         ALTER TABLE session_tabs RENAME TO old_tabs;
         CREATE TABLE session_tabs (
             win INTEGER NOT NULL, ws INTEGER NOT NULL, pos INTEGER NOT NULL, title TEXT NOT NULL, history TEXT NOT NULL,
             cursor INTEGER NOT NULL, grp INTEGER, muted INTEGER NOT NULL, PRIMARY KEY (win, ws, pos)
         );
         INSERT INTO session_tabs SELECT 1, ws, pos, title, history, cursor, grp, muted FROM old_tabs;
         DROP TABLE old_tabs;

         ALTER TABLE downloads RENAME TO old_downloads;
         CREATE TABLE downloads (
             win INTEGER NOT NULL DEFAULT 1, pos INTEGER NOT NULL, name TEXT NOT NULL, origin TEXT NOT NULL, url TEXT NOT NULL,
             path TEXT, received INTEGER NOT NULL, total INTEGER, state TEXT NOT NULL, finished INTEGER, who TEXT, site TEXT,
             top TEXT, validator TEXT, place TEXT, have INTEGER, PRIMARY KEY (win, pos)
         );
         INSERT INTO downloads
             SELECT 1, pos, name, origin, url, path, received, total, state, finished, who, site, top, validator, place, have
             FROM old_downloads;
         DROP TABLE old_downloads;",
    ),
    // v8: groups have a colour.
    Migration::Sql("ALTER TABLE session_groups ADD COLUMN color INTEGER NOT NULL DEFAULT 0;"),
    // v9: every visit has its time (of earlier ones only the last is known); bookmarks are in
    // folders and in an order ([`crate::bookmarks`]: 1 is the bar's); downloads have a number
    // that other windows can call them by. `stamps`: what goes up tells other windows that
    // there is something new.
    Migration::Sql(
        "CREATE TABLE visits (id INTEGER PRIMARY KEY, url TEXT NOT NULL, at INTEGER NOT NULL);
         INSERT INTO visits (url, at) SELECT url, last_visit FROM history
             WHERE url IS NOT NULL AND last_visit IS NOT NULL ORDER BY last_visit;
         CREATE INDEX visits_at ON visits(at);
         CREATE INDEX visits_url ON visits(url);

         CREATE TABLE marks (
             id INTEGER PRIMARY KEY, parent INTEGER NOT NULL, pos INTEGER NOT NULL, url TEXT, title TEXT NOT NULL, added INTEGER NOT NULL
         );
         INSERT INTO marks (id, parent, pos, url, title, added)
             SELECT 9 + ROW_NUMBER() OVER (ORDER BY added DESC, rowid DESC), 1,
                    ROW_NUMBER() OVER (ORDER BY added DESC, rowid DESC) - 1, url, title, added FROM bookmarks
             WHERE url IS NOT NULL;
         DROP TABLE bookmarks;

         ALTER TABLE downloads ADD COLUMN no INTEGER NOT NULL DEFAULT 0;
         UPDATE downloads SET no = rowid;
         CREATE TABLE stamps (what TEXT PRIMARY KEY, n INTEGER NOT NULL);",
    ),
    // v10: where each window is on the screen ([`crate::windows::Place`]).
    Migration::Sql("ALTER TABLE windows ADD COLUMN place TEXT;"),
];

/// What a window hears of others ([`Profile::watch`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum News {
    /// A setting changed.
    Settings,
    /// Someone has a word for this window ([`Profile::words`]).
    Words,
    Bookmarks,
    /// Some of the history was deleted.
    History,
    /// The downloads of a window.
    Downloads,
}

/// What [`Profile::apply`] made of things that this window has in memory, too.
#[derive(Debug, Default)]
pub struct Applied {
    pub bookmarks: Option<Bookmarks>,
    /// Some was deleted.
    pub history: Option<Vec<HistoryEntry>>,
}

/// The names of `stamps`.
const STAMPS: [(&str, News); 3] = [("bookmarks", News::Bookmarks), ("history", News::History), ("downloads", News::Downloads)];

pub(crate) fn stamp(conn: &Connection, what: News) -> rusqlite::Result<()> {
    if let Some((name, _)) = STAMPS.iter().find(|(_, n)| *n == what) {
        conn.execute("INSERT INTO stamps (what, n) VALUES (?1, 1) ON CONFLICT(what) DO UPDATE SET n = n + 1", [name])?;
    }
    Ok(())
}

fn stamps_in(conn: &Connection) -> Option<[i64; 3]> {
    let mut out = [0; 3];
    for ((name, _), n) in STAMPS.iter().zip(&mut out) {
        *n = conn.query_row("SELECT COALESCE((SELECT n FROM stamps WHERE what = ?1), 0)", [name], |r| r.get(0)).ok()?;
    }
    Some(out)
}

/// The bookmarks as they are stored. (A row that is damaged is left out.)
fn marks_in(conn: &Connection) -> rusqlite::Result<Bookmarks> {
    let mut stmt = conn.prepare("SELECT id, parent, url, title, added FROM marks ORDER BY parent, pos, id")?;
    let rows = stmt.query_map([], |r| {
        let mark = || -> rusqlite::Result<Mark> {
            Ok(Mark { id: r.get(0)?, parent: r.get(1)?, url: r.get(2)?, title: r.get(3)?, added: r.get(4)? })
        };
        Ok(mark().ok())
    })?;
    let marks = rows.collect::<rusqlite::Result<Vec<_>>>()?.into_iter().flatten().filter(|m| m.id >= crate::bookmarks::FIRST).collect();
    let next = conn.query_row("SELECT COALESCE((SELECT n FROM stamps WHERE what = 'next mark'), 0)", [], |r| r.get(0))?;
    Ok(Bookmarks::of(marks, next))
}

/// Each mark with its place in its folder.
fn placed(b: &Bookmarks) -> std::collections::HashMap<i64, (i64, &Mark)> {
    let mut places: std::collections::HashMap<i64, i64> = Default::default();
    let place = |m: &Mark, places: &mut std::collections::HashMap<i64, i64>| {
        let n = places.entry(m.parent).or_default();
        *n += 1;
        *n - 1
    };
    b.all().iter().map(|m| (m.id, (place(m, &mut places), m))).collect()
}

/// Writes what is different.
fn save_marks(conn: &Connection, before: &Bookmarks, now: &Bookmarks) -> rusqlite::Result<()> {
    let (old, new) = (placed(before), placed(now));
    let mut delete = conn.prepare("DELETE FROM marks WHERE id = ?1")?;
    for id in old.keys().filter(|id| !new.contains_key(id)) {
        delete.execute([id])?;
    }
    let mut put = conn.prepare("INSERT OR REPLACE INTO marks (id, parent, pos, url, title, added) VALUES (?1, ?2, ?3, ?4, ?5, ?6)")?;
    for (id, (pos, m)) in new.iter().filter(|(id, at)| old.get(id) != Some(at)) {
        put.execute(params![id, m.parent, pos, m.url, m.title, m.added])?;
    }
    conn.execute("INSERT OR REPLACE INTO stamps (what, n) VALUES ('next mark', ?1)", [now.next()])?;
    stamp(conn, News::Bookmarks)
}

/// Deletes visits, and counts again what is left of their addresses. (The title is that of
/// the newest one, and goes with it.)
fn forget_visits(conn: &Connection, which: &str, by: &dyn rusqlite::ToSql) -> rusqlite::Result<()> {
    conn.execute_batch("CREATE TEMP TABLE IF NOT EXISTS gone (url TEXT PRIMARY KEY, n INTEGER NOT NULL); DELETE FROM gone;")?;
    conn.execute(&format!("INSERT INTO gone SELECT url, COUNT(*) FROM visits WHERE {which} GROUP BY url"), [by])?;
    conn.execute(&format!("DELETE FROM visits WHERE {which}"), [by])?;
    conn.execute_batch(
        "DELETE FROM history WHERE url IN (SELECT url FROM gone) AND NOT EXISTS (SELECT 1 FROM visits v WHERE v.url = history.url);
         UPDATE history SET visits = MAX(1, visits - (SELECT n FROM gone g WHERE g.url = history.url)),
                            title = CASE WHEN last_visit > (SELECT MAX(at) FROM visits v WHERE v.url = history.url) THEN '' ELSE title END,
                            last_visit = (SELECT MAX(at) FROM visits v WHERE v.url = history.url)
             WHERE url IN (SELECT url FROM gone);
         DELETE FROM gone;",
    )
}

/// How every connection to the profile writes. (What is deleted is overwritten, too.)
const PRAGMAS: &str = "PRAGMA journal_mode = WAL; PRAGMA synchronous = NORMAL; PRAGMA secure_delete = ON; PRAGMA temp_store = MEMORY;";

/// How many visits go in one step of clearing, and how long others get between steps.
const CLEAR_STEP: usize = 1000;
const CLEAR_PAUSE: std::time::Duration = std::time::Duration::from_millis(5);

/// The row of `stamps` that notes an order to clear.
fn note_of(since: i64, until: i64) -> String {
    format!("clear {since} {until}")
}

/// Unix ms of the start of what is to be forgotten.
pub(crate) fn since_ms(since: Option<SystemTime>) -> i64 {
    since.map_or(i64::MIN, |t| t.duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64))
}

#[derive(Debug, thiserror::Error)]
pub enum ProfileError {
    #[error("profile store: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("profile store: {0}")]
    Schema(#[from] SchemaError),
    #[error("profile folder: {0}")]
    Io(#[from] std::io::Error),
    #[error("this profile has no window yet")]
    NoWindow,
}

impl ProfileError {
    /// Whether the version before couldn't open it either ([`schema::was_so_before`]).
    pub fn was_so_before(&self) -> bool {
        match self {
            Self::Sqlite(e) => schema::was_damaged(e),
            Self::Schema(e) => schema::was_so_before(e),
            _ => false,
        }
    }
}

pub struct Profile {
    pub(crate) dir: PathBuf,
    pub(crate) conn: Connection,
    /// Which window this is: [`Profile::begin`].
    pub(crate) window: Option<Held>,
    /// The session as last saved, to skip identical writes.
    saved: Option<Session>,
}

/// How often a window looks for settings that another one changed.
const WATCH_EVERY: std::time::Duration = std::time::Duration::from_millis(700);

fn settings_in(conn: &Connection) -> Result<Vec<(String, String)>, ProfileError> {
    let mut stmt = conn.prepare("SELECT key, value FROM settings ORDER BY key")?;
    // (What isn't text was damaged, and is left out.)
    let rows = stmt.query_map([], |r| Ok(r.get(0).ok().zip(r.get(1).ok())))?;
    Ok(rows.collect::<Result<Vec<_>, _>>()?.into_iter().flatten().collect())
}

fn site_settings_in(conn: &Connection) -> Result<Vec<(String, String, String)>, ProfileError> {
    let mut stmt = conn.prepare("SELECT site, key, value FROM site_settings ORDER BY site, key")?;
    let rows = stmt.query_map([], |r| Ok(r.get(0).ok().zip(r.get(1).ok()).zip(r.get(2).ok()).map(|((s, k), v)| (s, k, v))))?;
    Ok(rows.collect::<Result<Vec<_>, _>>()?.into_iter().flatten().collect())
}

pub(crate) fn now_ms() -> i64 {
    SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64)
}

impl Profile {
    /// Where the profile lives unless `OXIDE_PROFILE` says otherwise.
    pub fn default_dir() -> Option<PathBuf> {
        if let Some(p) = std::env::var_os("OXIDE_PROFILE") {
            return Some(PathBuf::from(p));
        }
        if cfg!(windows) {
            return std::env::var_os("LOCALAPPDATA").map(|d| PathBuf::from(d).join("Oxide").join("Profile"));
        }
        std::env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local").join("share")))
            .map(|d| d.join("oxide").join("profile"))
    }

    /// Opens (creating if needed) the profile in `dir`.
    pub fn open(dir: &Path) -> Result<Self, ProfileError> {
        let _ = std::fs::create_dir_all(dir);
        let conn = Connection::open(dir.join("browser.db"))?;
        Self::init(dir, conn)
    }

    /// A profile that lives only in memory (tests, `--incognito`-style runs).
    pub fn in_memory() -> Result<Self, ProfileError> {
        Self::init(Path::new(""), Connection::open_in_memory()?)
    }

    fn init(dir: &Path, mut conn: Connection) -> Result<Self, ProfileError> {
        conn.execute_batch(PRAGMAS)?;
        schema::migrate(&mut conn, "browser.db", MIGRATIONS)?;
        Ok(Self { dir: dir.to_path_buf(), conn, window: None, saved: None })
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Most recent visits first.
    pub fn history(&self) -> Result<Vec<HistoryEntry>, ProfileError> {
        let mut stmt =
            self.conn.prepare("SELECT url, title, visits, last_visit FROM history ORDER BY last_visit DESC, rowid DESC LIMIT ?1")?;
        let rows = stmt.query_map([HISTORY_IN_MEMORY as i64], |r| {
            let visits = r.get::<_, i64>(2)?.clamp(1, i64::from(u32::MAX)) as u32;
            Ok(HistoryEntry { url: r.get(0)?, title: r.get(1)?, visits, last: r.get(3)? })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    pub fn bookmarks(&self) -> Result<Bookmarks, ProfileError> {
        Ok(marks_in(&self.conn)?)
    }

    pub fn visit_count(&self, url: &str) -> u32 {
        self.conn.query_row("SELECT visits FROM history WHERE url = ?1", [url], |r| r.get(0)).unwrap_or(0)
    }

    /// The same profile once more, for a thread of its own: what takes long there keeps no
    /// window from drawing.
    fn second(&self) -> Result<Self, ProfileError> {
        // (One in memory has no file to open again.)
        if self.dir.as_os_str().is_empty() {
            return Err(std::io::Error::other("the profile has no file").into());
        }
        let conn = Connection::open(self.dir.join("browser.db"))?;
        conn.busy_timeout(std::time::Duration::from_secs(10))?;
        conn.execute_batch(PRAGMAS)?;
        // (The same window, without its lock: the first one keeps that.)
        let window = self.window.as_ref().map(|w| windows::Held::without_lock(w.id));
        Ok(Self { dir: self.dir.clone(), conn, window, saved: None })
    }

    /// Runs `what` on a thread of its own, with a connection of its own. `None`: there is no
    /// thread or no connection, and `what` is not run.
    pub fn apart(&self, what: impl FnOnce(&mut Profile) + Send + 'static) -> Option<std::thread::JoinHandle<()>> {
        let mut second = self.second().inspect_err(|e| tracing::warn!(error = %e, "couldn't open the profile again")).ok()?;
        std::thread::Builder::new()
            .name("oxide-profile".into())
            .spawn(move || what(&mut second))
            .inspect_err(|e| tracing::warn!(error = %e, "no thread for the profile"))
            .ok()
    }

    /// Writes down that the history from `since` to this moment is to go, so that a browser
    /// that ends before it is gone goes on with it next time. Each order is noted by itself:
    /// put together with another, it would take what is between them, too.
    pub fn order_clearing(&mut self, since: Option<SystemTime>) -> Result<(i64, i64), ProfileError> {
        // The steps reach to the moment of the order, before any waiting.
        let (since, until) = (since_ms(since), now_ms());
        let tx = self.conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        // (What is dated in the future, by a clock that was wrong, goes at once. The future
        // begins now that nobody else can write: what another window wrote while this one
        // waited for its turn is between the two moments, and stays.)
        let now = now_ms();
        forget_visits(&tx, "at > ?1", &now)?;
        tx.execute("DELETE FROM history WHERE last_visit > ?1", [now])?;
        tx.execute("INSERT OR IGNORE INTO stamps (what, n) VALUES (?1, 0)", [note_of(since, until)])?;
        tx.commit()?;
        Ok((since, until))
    }

    /// The orders whose visits may not all be gone: from when to when.
    pub fn unfinished_clearings(&self) -> Vec<(i64, i64)> {
        let read = || -> rusqlite::Result<Vec<String>> {
            let mut stmt = self.conn.prepare("SELECT what FROM stamps WHERE what LIKE 'clear %'")?;
            stmt.query_map([], |r| r.get(0))?.collect()
        };
        let notes = read().unwrap_or_default();
        let range = |note: &String| {
            let mut n = note.split(' ').skip(1).map(|n| n.parse().ok());
            Some((n.next()??, n.next()??))
        };
        notes.iter().filter_map(range).collect()
    }

    /// Deletes the visits from `since` to `until`, a few at a time: other windows write to the
    /// same file, and this one does, too, and neither is to wait for long. What is visited
    /// meanwhile stays.
    pub fn clear_history_in_steps(&mut self, since: i64, until: i64) -> Result<(), ProfileError> {
        self.clear_in(since, until, CLEAR_STEP)
    }

    fn clear_in(&mut self, since: i64, until: i64, step: usize) -> Result<(), ProfileError> {
        let which =
            format!("rowid IN (SELECT rowid FROM visits WHERE at >= ?1 AND at <= {until} ORDER BY at DESC, rowid DESC LIMIT {step})");
        loop {
            let tx = self.conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            let any: bool =
                tx.query_row("SELECT EXISTS (SELECT 1 FROM visits WHERE at >= ?1 AND at <= ?2)", [since, until], |r| r.get(0))?;
            if !any {
                break;
            }
            forget_visits(&tx, &which, &since)?;
            tx.commit()?;
            std::thread::sleep(CLEAR_PAUSE);
        }
        // Addresses without any visit noted, as old profiles have them.
        loop {
            let gone = self.conn.execute(
                &format!(
                    "DELETE FROM history WHERE rowid IN (SELECT h.rowid FROM history h WHERE h.last_visit >= ?1 AND h.last_visit <= ?2
                         AND NOT EXISTS (SELECT 1 FROM visits v WHERE v.url = h.url) LIMIT {step})"
                ),
                [since, until],
            )?;
            if gone == 0 {
                break;
            }
            std::thread::sleep(CLEAR_PAUSE);
        }
        let tx = self.conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        tx.execute("DELETE FROM stamps WHERE what = ?1", [note_of(since, until)])?;
        stamp(&tx, News::History)?;
        tx.commit()?;
        schema::settle(&self.conn);
        Ok(())
    }

    /// Records history and bookmark changes: to what is there now, whatever other windows did.
    pub fn apply(&mut self, changes: &[ProfileChange]) -> Result<Applied, ProfileError> {
        let mut out = Applied::default();
        if changes.is_empty() {
            return Ok(out);
        }
        let tx = self.conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let now = now_ms();
        let (mut forgot, mut gone) = (false, false);
        if changes.iter().any(|c| matches!(c, ProfileChange::Marks(_))) {
            let before = marks_in(&tx)?;
            let mut marks = before.clone();
            for c in changes {
                if let ProfileChange::Marks(edit) = c {
                    marks.apply(edit, now);
                }
            }
            save_marks(&tx, &before, &marks)?;
            gone = before.len() > marks.len();
            out.bookmarks = Some(marks);
        }
        for c in changes {
            match c {
                ProfileChange::Visit(e) => {
                    tx.execute(
                        "INSERT INTO history (url, title, visits, last_visit) VALUES (?1, ?2, 1, ?3)
                         ON CONFLICT(url) DO UPDATE SET title = excluded.title, visits = visits + 1, last_visit = excluded.last_visit",
                        params![e.url, e.title, now],
                    )?;
                    tx.execute("INSERT INTO visits (url, at) VALUES (?1, ?2)", params![e.url, now])?;
                }
                ProfileChange::Marks(_) => {}
                ProfileChange::ClearHistory { since: None } => {
                    tx.execute_batch("DELETE FROM visits; DELETE FROM history;")?;
                    forgot = true;
                }
                ProfileChange::ClearHistory { since } => {
                    forget_visits(&tx, "at >= ?1", &since_ms(*since))?;
                    forgot = true;
                }
                ProfileChange::Forget(urls) => {
                    for url in urls {
                        tx.execute("DELETE FROM visits WHERE url = ?1", [url])?;
                        tx.execute("DELETE FROM history WHERE url = ?1", [url])?;
                    }
                    forgot = true;
                }
                ProfileChange::ForgetDay(day) => {
                    forget_visits(&tx, "date(at / 1000, 'unixepoch', 'localtime') = ?1", day)?;
                    forgot = true;
                }
            }
        }
        if forgot {
            stamp(&tx, News::History)?;
        }
        tx.commit()?;
        if forgot || gone {
            schema::settle(&self.conn);
        }
        if forgot {
            out.history = Some(self.history()?);
        }
        Ok(out)
    }

    /// What the user has set: every key and value.
    pub fn settings(&self) -> Result<Vec<(String, String)>, ProfileError> {
        settings_in(&self.conn)
    }

    /// What the user has set for sites: site, key and value.
    pub fn site_settings(&self) -> Result<Vec<(String, String, String)>, ProfileError> {
        site_settings_in(&self.conn)
    }

    /// Writes settings, all of them or none (`None`: it is no longer set). `site`: for that
    /// site alone.
    pub fn save_settings<'a>(
        &mut self,
        changes: impl IntoIterator<Item = (Option<&'a str>, &'a str, Option<&'a str>)>,
    ) -> Result<(), ProfileError> {
        let tx = self.conn.transaction()?;
        for (site, key, value) in changes {
            match (site, value) {
                (None, Some(v)) => tx.execute("INSERT OR REPLACE INTO settings (key, value) VALUES (?1, ?2)", [key, v])?,
                (None, None) => tx.execute("DELETE FROM settings WHERE key = ?1", [key])?,
                (Some(s), Some(v)) => {
                    tx.execute("INSERT OR REPLACE INTO site_settings (site, key, value) VALUES (?1, ?2, ?3)", [s, key, v])?
                }
                (Some(s), None) => tx.execute("DELETE FROM site_settings WHERE site = ?1 AND key = ?2", [s, key])?,
            };
        }
        tx.commit()?;
        Ok(())
    }

    /// Calls `changed` whenever another window with this profile changes something of which
    /// there is [`News`]. (This one's own changes count as well, now and then.) Ends when
    /// `changed` returns false.
    pub fn watch(&self, changed: impl Fn(News) -> bool + Send + 'static) {
        if self.dir.as_os_str().is_empty() {
            return;
        }
        let Ok(conn) = Connection::open_with_flags(self.dir.join("browser.db"), rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY) else { return };
        let me = self.window.as_ref().map(|w| w.id);
        let bell = me.and_then(|id| Bell::new(&self.dir, id));
        let watch = move || {
            let has_words = || me.is_some_and(|id| windows::has_words(&conn, id));
            let _ = conn.busy_timeout(std::time::Duration::from_secs(1));
            // (It changes when another connection writes anything, and costs next to nothing.)
            let version = || conn.query_row("PRAGMA data_version", [], |r| r.get::<_, i64>(0)).ok();
            let all = || Some((settings_in(&conn).ok()?, site_settings_in(&conn).ok()?));
            let (mut seen, mut known, mut stamps) = (version(), all(), stamps_in(&conn));
            // (It may have been told something before this began.)
            if has_words() && !changed(News::Words) {
                return;
            }
            loop {
                nudge::pause(bell.as_ref(), WATCH_EVERY);
                let now = version();
                if now.is_none() || now == seen {
                    continue;
                }
                // (If it can't be read now, then the next time.)
                let (new, news) = (all(), stamps_in(&conn));
                if new.is_none() || news.is_none() {
                    continue;
                }
                seen = now;
                if new != known {
                    known = new;
                    if !changed(News::Settings) {
                        return;
                    }
                }
                for (i, (_, what)) in STAMPS.iter().enumerate() {
                    if news.map(|n| n[i]) != stamps.map(|n| n[i]) && !changed(*what) {
                        return;
                    }
                }
                stamps = news;
                if has_words() && !changed(News::Words) {
                    return;
                }
            }
        };
        if let Err(e) = std::thread::Builder::new().name("oxide-settings".into()).spawn(watch) {
            tracing::warn!(error = %e, "other windows' settings won't be seen");
        }
    }

    fn own(&self) -> Result<i64, ProfileError> {
        self.window.as_ref().map(|w| w.id).ok_or(ProfileError::NoWindow)
    }

    /// Saves this window's list of downloads in place of the one there was.
    pub fn save_downloads(&mut self, items: &[Item]) -> Result<(), ProfileError> {
        let win = self.own()?;
        let tx = self.conn.transaction()?;
        let before = tx.execute("DELETE FROM downloads WHERE win = ?1", [win])?;
        for (pos, i) in items.iter().enumerate() {
            let state = match &i.state {
                State::Asking => continue,
                State::Running => "running",
                State::Done => "done",
                State::Cancelled => "cancelled",
                State::Failed(why) => why,
            };
            let finished = i.finished.map(|t| t.duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64));
            // A path that isn't Unicode can't be kept as text: the entry stays, without its file.
            let path = i.path.as_ref().and_then(|p| p.to_str());
            let who = i.asked.as_ref().map(|a| if a.by.is_some() { "site" } else { "user" });
            let (site, top) = i.asked.as_ref().map_or((None, None), |a| (a.by.as_deref(), a.top.as_deref()));
            tx.execute(
                "INSERT INTO downloads (pos, name, origin, url, path, received, total, state, finished, who, site, top,
                                        validator, place, have, win, no)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17)",
                params![
                    pos as i64,
                    i.name,
                    i.from,
                    i.url,
                    path,
                    i.received as i64,
                    i.total.map(|t| t as i64),
                    state,
                    finished,
                    who,
                    site,
                    top,
                    i.part.as_ref().map(|p| p.validator.as_str()),
                    i.part.as_ref().map(|p| p.place.as_str()),
                    i.part.as_ref().map(|p| p.have as i64),
                    win,
                    i.id.0 as i64,
                ],
            )?;
        }
        stamp(&tx, News::Downloads)?;
        tx.commit()?;
        if before > items.len() {
            schema::settle(&self.conn);
        }
        Ok(())
    }

    /// This window's list of downloads, newest first.
    pub fn downloads(&self) -> Result<Vec<Item>, ProfileError> {
        let mut items = self.downloads_where("win = ?1", self.own()?)?;
        items.iter_mut().for_each(|i| i.id = DownloadId(0));
        Ok(items)
    }

    /// Those of all other windows. Their numbers say whose they are ([`DownloadId::elsewhere`]).
    pub fn other_downloads(&self) -> Result<Vec<Item>, ProfileError> {
        self.downloads_where("win <> ?1", self.own()?)
    }

    pub(crate) fn downloads_where(&self, which: &str, by: i64) -> Result<Vec<Item>, ProfileError> {
        Self::downloads_in(&self.conn, which, by)
    }

    pub(crate) fn downloads_in(conn: &Connection, which: &str, by: i64) -> Result<Vec<Item>, ProfileError> {
        let mut stmt = conn.prepare(&format!(
            "SELECT name, origin, url, path, received, total, state, finished, who, site, top, validator, place, have, win, no
             FROM downloads WHERE {which} ORDER BY win, pos"
        ))?;
        let rows = stmt.query_map([by], |r| {
            let name: String = r.get(0)?;
            let total = r.get::<_, Option<i64>>(5)?.map(|t| t.max(0) as u64);
            // (What was damaged can't go on, and starts over.)
            let version = r.get::<_, Option<String>>(11).ok().flatten().and_then(|v| Validator::parse(&v));
            let place = r.get::<_, Option<String>>(12).ok().flatten();
            let have = r.get::<_, Option<i64>>(13).ok().flatten().and_then(|n| u64::try_from(n).ok()).filter(|&n| n > 0);
            let part = version.zip(place).zip(have).map(|((validator, place), have)| Partial { validator, place, have, total });
            Ok(Item {
                part,
                id: DownloadId::of(r.get(14)?, r.get(15)?),
                program: crate::downloads::names::is_program(&name),
                name,
                from: r.get(1)?,
                url: r.get(2)?,
                path: r.get::<_, Option<String>>(3)?.map(PathBuf::from),
                received: r.get::<_, i64>(4)?.max(0) as u64,
                total,
                state: match r.get::<_, String>(6)?.as_str() {
                    "running" => State::Running,
                    "done" => State::Done,
                    "cancelled" => State::Cancelled,
                    why => State::Failed(why.to_string()),
                },
                speed: 0.0,
                choose: false,
                // (A time that no clock has is damage.)
                finished: r
                    .get::<_, Option<i64>>(7)?
                    .and_then(|t| SystemTime::UNIX_EPOCH.checked_add(std::time::Duration::from_millis(t.max(0) as u64))),
                asked: match (r.get::<_, Option<String>>(8)?.as_deref(), r.get::<_, Option<String>>(9)?) {
                    (Some("user"), _) => Some(Asked { by: None, top: r.get(10)? }),
                    (Some("site"), Some(site)) => Some(Asked { by: Some(site), top: r.get(10)? }),
                    _ => None,
                },
            })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Saves the open session of this window (skipped when nothing changed since the last save).
    pub fn save_session(&mut self, session: &Session) -> Result<bool, ProfileError> {
        if self.saved.as_ref() == Some(session) {
            return Ok(false);
        }
        let win = self.own()?;
        let tx = self.conn.transaction()?;
        write_session(&tx, win, session)?;
        tx.commit()?;
        self.saved = Some(session.clone());
        Ok(true)
    }

    /// What a window saved last, if it did.
    pub(crate) fn session_of(&self, win: i64) -> Result<Option<Session>, ProfileError> {
        session_in(&self.conn, win)
    }
    /// The browser to start with: the session of window `win` with stored history and
    /// bookmarks, or an empty one at the first start.
    pub(crate) fn load_browser(&mut self, win: i64) -> Browser {
        let history = self.history().unwrap_or_default();
        let bookmarks = self.bookmarks().unwrap_or_default();
        match self.session_of(win) {
            Ok(Some(s)) => {
                self.saved = Some(s.clone());
                Browser::from_session(s, history, bookmarks)
            }
            // The first start: an empty tab.
            Ok(None) => Browser::from_session(Session::default(), history, bookmarks),
            Err(e) => {
                tracing::warn!(error = %e, "couldn't read the saved session; starting fresh");
                Browser::from_session(Session::default(), history, bookmarks)
            }
        }
    }
}

/// Writes down what window `win` has open.
pub(crate) fn write_session(tx: &Connection, win: i64, session: &Session) -> Result<(), ProfileError> {
    tx.execute("UPDATE windows SET active_workspace = ?2, saved = ?3 WHERE id = ?1", [win, session.active_workspace as i64, now_ms()])?;
    for table in ["session_workspaces", "session_groups", "session_tabs"] {
        tx.execute(&format!("DELETE FROM {table} WHERE win = ?1"), [win])?;
    }
    let put_tab = |ws: i64, pos: usize, t: &SessionTab| {
        tx.execute(
            "INSERT INTO session_tabs (win, ws, pos, title, history, cursor, grp, muted) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![win, ws, pos as i64, t.title, t.history.join("\n"), t.cursor as i64, t.group.map(|g| g as i64), t.muted],
        )
    };
    for (i, t) in session.essentials.iter().enumerate() {
        put_tab(-1, i, t)?;
    }
    for (w, ws) in session.workspaces.iter().enumerate() {
        tx.execute(
            "INSERT INTO session_workspaces (win, pos, name, active, split) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![win, w as i64, ws.name, ws.active.map(|a| a as i64), ws.split.map(|a| a as i64)],
        )?;
        for (g, grp) in ws.groups.iter().enumerate() {
            tx.execute(
                "INSERT INTO session_groups (win, ws, pos, name, collapsed, color) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![win, w as i64, g as i64, grp.name, grp.collapsed, grp.color.number() as i64],
            )?;
        }
        for (i, t) in ws.tabs.iter().enumerate() {
            put_tab(w as i64, i, t)?;
        }
    }
    Ok(())
}

/// What window `win` wrote down last, if it did.
pub(crate) fn session_in(conn: &Connection, win: i64) -> Result<Option<Session>, ProfileError> {
    let workspaces_n: i64 = conn.query_row("SELECT COUNT(*) FROM session_workspaces WHERE win = ?1", [win], |r| r.get(0))?;
    if workspaces_n == 0 {
        return Ok(None);
    }
    let tabs = |ws: i64| -> Result<Vec<SessionTab>, ProfileError> {
        let mut stmt =
            conn.prepare("SELECT title, history, cursor, grp, muted FROM session_tabs WHERE win = ?1 AND ws = ?2 ORDER BY pos")?;
        let rows = stmt.query_map([win, ws], |r| {
            Ok(SessionTab {
                title: r.get(0)?,
                history: r.get::<_, String>(1)?.split('\n').filter(|s| !s.is_empty()).map(str::to_string).collect(),
                cursor: r.get::<_, i64>(2)?.max(0) as usize,
                group: r.get::<_, Option<i64>>(3)?.map(|g| g.max(0) as usize),
                muted: r.get(4)?,
            })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    };
    let mut workspaces = Vec::new();
    let mut stmt = conn.prepare("SELECT pos, name, active, split FROM session_workspaces WHERE win = ?1 ORDER BY pos")?;
    let rows: Vec<(i64, String, Option<i64>, Option<i64>)> =
        stmt.query_map([win], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?.collect::<Result<_, _>>()?;
    for (pos, name, active, split) in rows {
        let mut gs = conn.prepare("SELECT name, collapsed, color FROM session_groups WHERE win = ?1 AND ws = ?2 ORDER BY pos")?;
        let group = |r: &rusqlite::Row| {
            let color = GroupColor::of(usize::try_from(r.get::<_, i64>(2)?).unwrap_or(0));
            Ok(SessionGroup { name: r.get(0)?, color, collapsed: r.get(1)? })
        };
        let groups = gs.query_map([win, pos], group)?.collect::<Result<_, _>>()?;
        workspaces.push(SessionWorkspace {
            name,
            groups,
            tabs: tabs(pos)?,
            active: active.map(|a| a.max(0) as usize),
            split: split.map(|a| a.max(0) as usize),
        });
    }
    let active_workspace: i64 = conn.query_row("SELECT active_workspace FROM windows WHERE id = ?1", [win], |r| r.get(0)).unwrap_or(0);
    Ok(Some(Session { essentials: tabs(-1)?, workspaces, active_workspace: active_workspace.max(0) as usize }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bookmarks::{BAR, Edit, OTHER};
    use crate::past;

    fn add(url: &str, title: &str) -> Edit {
        Edit::Add { parent: BAR, at: None, url: url.into(), title: title.into() }
    }

    /// A profile as Phase 22 left it: nothing of it is lost.
    #[test]
    fn a_profile_of_version_8_keeps_its_bookmarks_history_and_settings() {
        let dir = fixture_dir("v8");
        let c = Connection::open(dir.join("browser.db")).unwrap();
        for m in &MIGRATIONS[..8] {
            m.apply(&c).unwrap();
        }
        c.execute_batch(
            "PRAGMA user_version = 8;
             INSERT INTO history VALUES ('https://a.test/', 'A', 7, 1000), ('https://b.test/', 'B', 1, 2000);
             INSERT INTO bookmarks VALUES ('https://a.test/', 'A', 10), ('https://c.test/', 'C', 30), ('https://b.test/', 'B', 20);
             INSERT INTO settings VALUES ('page.zoom', '120');
             INSERT INTO site_settings VALUES ('a.test', 'zoom', '150');
             INSERT INTO downloads (win, pos, name, origin, url, received, state) VALUES
                 (1, 0, 'a.zip', 'a.test', 'https://a.test/a.zip', 7, 'done'), (1, 1, 'b.zip', 'a.test', 'https://a.test/b.zip', 7, 'done');",
        )
        .unwrap();
        drop(c);
        let p = Profile::open(&dir).unwrap();
        let history: Vec<_> = p.history().unwrap().into_iter().map(|h| (h.url, h.title, h.visits, h.last)).collect();
        assert_eq!(history, [("https://b.test/".into(), "B".into(), 1, 2000), ("https://a.test/".to_string(), "A".to_string(), 7, 1000)]);
        let marks = p.bookmarks().unwrap();
        assert_eq!(marks.in_folder(BAR).map(|m| (m.title.as_str(), m.added)).collect::<Vec<_>>(), [("C", 30), ("B", 20), ("A", 10)]);
        assert_eq!((marks.len(), marks.next()), (3, 13));
        assert_eq!((p.settings().unwrap().len(), p.site_settings().unwrap().len()), (1, 1));
        let found = past::find(&p.conn, &past::Wanted { most: 9, ..Default::default() }, || false).unwrap().unwrap();
        assert_eq!(found.visits.iter().map(|v| v.title.as_str()).collect::<Vec<_>>(), ["B", "A"]);
        let files = p.downloads_where("win = ?1", 1).unwrap();
        assert_eq!(files.iter().map(|f| f.name.as_str()).collect::<Vec<_>>(), ["a.zip", "b.zip"]);
        assert_ne!(files[0].id, files[1].id, "each can be told from the others");
        drop(p);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Nor is it in the files any more.
    #[test]
    fn what_is_deleted_leaves_the_disk() {
        let dir = std::env::temp_dir().join(format!("oxide-profile-gone-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut p = Profile::open(&dir).unwrap();
        let secret = "https://very-secret.test/";
        let entry = HistoryEntry { url: secret.into(), title: "S".into(), ..Default::default() };
        p.apply(&[ProfileChange::Visit(entry)]).unwrap();
        let there = || {
            std::fs::read_dir(&dir).unwrap().flatten().any(|f| {
                let bytes = std::fs::read(f.path()).unwrap_or_default();
                bytes.windows(secret.len()).any(|w| w == secret.as_bytes())
            })
        };
        assert!(there());
        p.apply(&[ProfileChange::Forget(vec![secret.into()])]).unwrap();
        assert!(!there());
        drop(p);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn history_is_found_by_day_and_forgotten_in_parts() {
        let mut p = Profile::in_memory().unwrap();
        let visit =
            |url: &str, title: &str| ProfileChange::Visit(HistoryEntry { url: url.into(), title: title.into(), ..Default::default() });
        let (a, b, c) = ("https://a.test/x", "https://b.test/", "https://c.test/");
        p.apply(&[visit(a, "Ärger <b>"), visit(b, "B"), visit(c, "C"), visit(a, "Ärger <b>"), visit(b, "B")]).unwrap();
        // The first visits were three days ago, at noon.
        let ago = "(CAST(strftime('%s', 'now', 'localtime', '-3 days', 'start of day', '+12 hours', 'utc') AS INTEGER) * 1000)";
        p.conn
            .execute_batch(&format!(
                "UPDATE visits SET at = {ago} + id WHERE id <= 3; UPDATE history SET last_visit = {ago} WHERE url = '{c}';"
            ))
            .unwrap();
        let find = |p: &Profile, words: &str, most: usize| {
            past::find(&p.conn, &past::Wanted { words: words.into(), most, no: 1 }, || false).unwrap().unwrap()
        };
        let shown = |f: &past::Found| f.visits.iter().map(|v| (v.url.clone(), v.day == f.today)).collect::<Vec<_>>();
        let all = find(&p, "", 100);
        let s = |u: &str, today: bool| (u.to_string(), today);
        assert_eq!(shown(&all), [s(b, true), s(a, true), s(c, false), s(b, false), s(a, false)]);
        assert_eq!((all.visits[2].time.as_str(), all.more), ("12:00", false));
        assert_eq!(shown(&find(&p, "ärger A.TEST", 100)), [s(a, true), s(a, false)]);
        assert!(find(&p, "", 2).more && find(&p, "nothing", 9).visits.is_empty());
        // A day goes: what was there on another day stays, with fewer visits.
        let old = all.visits[2].day.clone();
        let left = p.apply(&[ProfileChange::ForgetDay(old)]).unwrap().history.unwrap();
        assert_eq!(left.iter().map(|h| (h.url.as_str(), h.visits)).collect::<Vec<_>>(), [(b, 1), (a, 1)]);
        assert_eq!(shown(&find(&p, "", 100)), [s(b, true), s(a, true)]);
        // One goes wholly.
        let left = p.apply(&[ProfileChange::Forget(vec![b.into()])]).unwrap().history.unwrap();
        assert_eq!((left.len(), shown(&find(&p, "", 9))), (1, vec![s(a, true)]));
        // And what was since a time.
        p.conn.execute_batch(&format!("UPDATE visits SET at = {ago}")).unwrap();
        p.apply(&[visit(a, "A"), visit(c, "C")]).unwrap();
        let since = Some(SystemTime::now() - std::time::Duration::from_secs(3600));
        let left = p.apply(&[ProfileChange::ClearHistory { since }]).unwrap().history.unwrap();
        assert_eq!((left.len(), left[0].url.as_str(), left[0].visits), (1, a, 1));
        assert_eq!(left[0].title, "", "what it was called then is forgotten, too");
        assert!(left[0].last < now_ms() - 3_600_000);
        let left = p.apply(&[ProfileChange::ClearHistory { since: None }]).unwrap().history.unwrap();
        assert!(left.is_empty() && find(&p, "", 9).visits.is_empty());
    }

    #[test]
    fn windows_change_bookmarks_together() {
        let dir = fixture_dir("marks");
        let (mut here, mut there) = (Profile::open(&dir).unwrap(), Profile::open(&dir).unwrap());
        let (tx, rx) = std::sync::mpsc::channel();
        there.watch(move |n| tx.send(n).is_ok());
        std::thread::sleep(WATCH_EVERY / 2);
        let apply = |p: &mut Profile, e: Edit| p.apply(&[ProfileChange::Marks(e)]).unwrap().bookmarks.unwrap();
        apply(&mut here, add("https://a.test/", "A"));
        assert_eq!(rx.recv_timeout(std::time::Duration::from_secs(10)), Ok(News::Bookmarks));
        // Each does it to what the other left.
        let b = apply(&mut there, Edit::AddFolder { parent: BAR, at: Some(0), title: "F".into() });
        let (folder, a) = (b.in_folder(BAR).next().unwrap().id, b.in_folder(BAR).nth(1).unwrap().id);
        let b = apply(&mut here, Edit::Move { ids: vec![a], parent: folder, at: None });
        assert_eq!(b.in_folder(folder).map(|m| m.id).collect::<Vec<_>>(), [a]);
        assert_eq!(there.bookmarks().unwrap(), Profile::open(&dir).unwrap().bookmarks().unwrap());
        // A number isn't used twice, or an old window would change the wrong one.
        let b = apply(&mut there, Edit::Delete(vec![folder]));
        assert!(b.is_empty());
        let b = apply(&mut here, Edit::Add { parent: OTHER, at: None, url: "https://b.test/".into(), title: "B".into() });
        assert!(b.all()[0].id > folder);
        // What is deleted leaves the suggestions of other windows.
        here.apply(&[ProfileChange::Forget(vec!["https://a.test/".into()])]).unwrap();
        while rx.recv_timeout(std::time::Duration::from_secs(10)).expect("it hears of it") != News::History {}
        drop((here, there, rx));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn history_bookmarks_and_session_survive_reopening() {
        let dir = std::env::temp_dir().join(format!("oxide-profile-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (session, url) = {
            let mut p = Profile::open(&dir).unwrap();
            let mut b = p.begin(crate::windows::Start::User { restore: true }).unwrap().unwrap().browser;
            assert!(b.history.is_empty(), "nothing is invented at the first start");
            let id = b.open_tab("https://example.com/page");
            b.edit_bookmarks(add("https://example.com/page", "Example page"));
            let visit = HistoryEntry { url: "https://example.com/page".into(), title: "Example page".into(), ..Default::default() };
            p.apply(&[ProfileChange::Visit(visit.clone()), ProfileChange::Visit(visit)]).unwrap();
            p.apply(&b.take_profile_changes()).unwrap();
            assert!(p.save_session(&b.session()).unwrap());
            assert!(!p.save_session(&b.session()).unwrap(), "unchanged sessions aren't rewritten");
            (b.session(), b.tab(id).unwrap().url().to_string())
        };
        let mut p = Profile::open(&dir).unwrap();
        assert_eq!(p.visit_count(&url), 2);
        let b = p.begin(crate::windows::Start::User { restore: true }).unwrap().unwrap().browser;
        assert_eq!(b.session(), session);
        assert!(b.is_bookmarked(&url));
        assert_eq!((b.history[0].url.as_str(), b.history[0].visits), (url.as_str(), 2), "most recent visit first");
        assert_eq!(b.active_tab().unwrap().url(), url, "the active tab is restored");
        drop(p);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn settings_survive_and_other_windows_hear_of_them() {
        let dir = fixture_dir("settings");
        let mut here = Profile::open(&dir).unwrap();
        let mut there = Profile::open(&dir).unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        there.watch(move |_| tx.send(()).is_ok());
        let visit = |url: &str| ProfileChange::Visit(HistoryEntry { url: url.into(), title: "A".into(), ..Default::default() });
        std::thread::sleep(WATCH_EVERY / 2);
        // What isn't a setting wakes nobody.
        here.apply(&[visit("https://a.test/")]).unwrap();
        assert!(rx.recv_timeout(WATCH_EVERY * 2).is_err());
        here.save_settings([(None, "page.zoom", Some("120")), (Some("a.test"), "zoom", Some("150")), (None, "gone", None)]).unwrap();
        rx.recv_timeout(std::time::Duration::from_secs(10)).expect("the other window hears of it");
        assert_eq!(there.settings().unwrap(), [("page.zoom".to_string(), "120".to_string())]);
        assert_eq!(there.site_settings().unwrap(), [("a.test".to_string(), "zoom".to_string(), "150".to_string())]);
        there.save_settings([(None, "page.zoom", None), (Some("a.test"), "zoom", None)]).unwrap();
        assert!(here.settings().unwrap().is_empty() && here.site_settings().unwrap().is_empty());
        // One row that isn't text doesn't take the others with it.
        here.conn.execute("INSERT INTO settings (key, value) VALUES ('a', x'ff00'), ('b', 'good')", []).unwrap();
        assert_eq!(here.settings().unwrap(), [("b".to_string(), "good".to_string())]);
        drop((here, there, rx));
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn fixture_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("oxide-profile-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// A `browser.db` as builds before schema versioning left it: the tables exist,
    /// `user_version` is 0, and there is user data in them.
    fn write_unversioned_profile(dir: &Path) {
        let conn = Connection::open(dir.join("browser.db")).unwrap();
        MIGRATIONS[0].apply(&conn).unwrap();
        conn.execute("INSERT INTO history (url, title, visits, last_visit) VALUES ('https://old.example/', 'Old', 3, 1000)", []).unwrap();
        conn.execute("INSERT INTO bookmarks (url, title, added) VALUES ('https://old.example/', 'Old', 1000)", []).unwrap();
        assert_eq!(schema::version(&conn).unwrap(), 0);
    }

    #[test]
    fn unversioned_profile_is_migrated_with_its_data() {
        let dir = fixture_dir("v0");
        write_unversioned_profile(&dir);
        let p = Profile::open(&dir).unwrap();
        assert_eq!(schema::version(&p.conn).unwrap() as usize, MIGRATIONS.len());
        assert_eq!(p.visit_count("https://old.example/"), 3);
        assert!(p.bookmarks().unwrap().has("https://old.example/"));
        drop(p);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn profile_from_a_newer_build_is_refused_untouched() {
        let dir = fixture_dir("newer");
        write_unversioned_profile(&dir);
        Connection::open(dir.join("browser.db")).unwrap().execute_batch("PRAGMA user_version = 999").unwrap();
        assert!(matches!(Profile::open(&dir), Err(ProfileError::Schema(SchemaError::TooNew { found: 999, .. }))));
        let conn = Connection::open(dir.join("browser.db")).unwrap();
        assert_eq!(schema::version(&conn).unwrap(), 999);
        let visits: i64 = conn.query_row("SELECT visits FROM history", [], |r| r.get(0)).unwrap();
        assert_eq!(visits, 3, "the newer profile's data is left alone");
        drop(conn);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn clearing_in_steps_leaves_what_comes_meanwhile_and_is_finished_later() {
        let dir = std::env::temp_dir().join(format!("oxide-steps-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut p = Profile::open(&dir).unwrap();
        for n in 0..20i64 {
            let url = format!("https://secretword.example/{}", n % 8);
            p.conn.execute("INSERT INTO visits (url, at) VALUES (?1, ?2)", params![url, 1000 + n]).unwrap();
            p.conn
                .execute(
                    "INSERT OR REPLACE INTO history (url, title, visits, last_visit) VALUES (?1, 'secretword', 2, ?2)",
                    params![url, 1000 + n],
                )
                .unwrap();
        }
        p.conn.execute("INSERT INTO visits (url, at) VALUES ('https://kept.example/', 5000)", []).unwrap();
        p.conn.execute("INSERT INTO history (url, title, visits, last_visit) VALUES ('https://kept.example/', '', 1, 5000)", []).unwrap();
        // One of a clock that was ahead, and two orders, of which only the second is done.
        p.conn.execute("INSERT INTO visits (url, at) VALUES ('https://secretword.example/later', ?1)", [now_ms() + 100_000]).unwrap();
        p.conn.execute("INSERT INTO stamps (what, n) VALUES (?1, 0)", [note_of(i64::MIN, 4000)]).unwrap();
        let ordered = p.order_clearing(Some(SystemTime::now())).unwrap();
        p.second().unwrap().clear_history_in_steps(ordered.0, ordered.1).unwrap();
        // (A browser that ended here finds it again.)
        drop(p);
        let p = Profile::open(&dir).unwrap();
        let [(since, until)] = p.unfinished_clearings()[..] else { panic!("{:?}", p.unfinished_clearings()) };
        let mut worker = p.second().unwrap();
        worker.clear_in(since, until, 3).unwrap();
        assert_eq!(p.history().unwrap().iter().map(|h| h.url.as_str()).collect::<Vec<_>>(), ["https://kept.example/"]);
        assert!(p.unfinished_clearings().is_empty());
        drop((worker, p));
        for file in std::fs::read_dir(&dir).unwrap().flatten().filter(|f| f.path().is_file()) {
            let bytes = std::fs::read(file.path()).unwrap();
            assert!(!bytes.windows(10).any(|w| w == b"secretword"), "{:?}", file.path());
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
