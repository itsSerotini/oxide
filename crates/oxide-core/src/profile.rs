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

use crate::downloads::{Asked, DownloadId, Item, State};
use crate::session::{ProfileChange, Session, SessionGroup, SessionTab, SessionWorkspace};
use crate::windows::nudge::{self, Bell};
use crate::windows::{self, Held};
use crate::{Browser, HistoryEntry};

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
];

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
        conn.execute_batch("PRAGMA journal_mode = WAL; PRAGMA synchronous = NORMAL;")?;
        schema::migrate(&mut conn, "browser.db", MIGRATIONS)?;
        Ok(Self { dir: dir.to_path_buf(), conn, window: None, saved: None })
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Most recent visits first.
    pub fn history(&self) -> Result<Vec<HistoryEntry>, ProfileError> {
        let mut stmt = self.conn.prepare("SELECT url, title FROM history ORDER BY last_visit DESC, rowid DESC LIMIT ?1")?;
        let rows = stmt.query_map([HISTORY_IN_MEMORY as i64], |r| Ok(HistoryEntry { url: r.get(0)?, title: r.get(1)? }))?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Most recently added first.
    pub fn bookmarks(&self) -> Result<Vec<HistoryEntry>, ProfileError> {
        let mut stmt = self.conn.prepare("SELECT url, title FROM bookmarks ORDER BY added DESC, rowid DESC")?;
        let rows = stmt.query_map([], |r| Ok(HistoryEntry { url: r.get(0)?, title: r.get(1)? }))?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    pub fn visit_count(&self, url: &str) -> u32 {
        self.conn.query_row("SELECT visits FROM history WHERE url = ?1", [url], |r| r.get(0)).unwrap_or(0)
    }

    /// Records history and bookmark changes.
    pub fn apply(&mut self, changes: &[ProfileChange]) -> Result<(), ProfileError> {
        if changes.is_empty() {
            return Ok(());
        }
        let tx = self.conn.transaction()?;
        let now = now_ms();
        for c in changes {
            match c {
                ProfileChange::Visit(e) => {
                    tx.execute(
                        "INSERT INTO history (url, title, visits, last_visit) VALUES (?1, ?2, 1, ?3)
                         ON CONFLICT(url) DO UPDATE SET title = excluded.title, visits = visits + 1, last_visit = excluded.last_visit",
                        params![e.url, e.title, now],
                    )?;
                }
                ProfileChange::Bookmark(e, true) => {
                    tx.execute("INSERT OR REPLACE INTO bookmarks (url, title, added) VALUES (?1, ?2, ?3)", params![e.url, e.title, now])?;
                }
                ProfileChange::Bookmark(e, false) => {
                    tx.execute("DELETE FROM bookmarks WHERE url = ?1", [&e.url])?;
                }
                ProfileChange::ClearHistory { since } => {
                    let since = since.map_or(i64::MIN, |t| t.duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64));
                    tx.execute("DELETE FROM history WHERE last_visit >= ?1", [since])?;
                }
            }
        }
        tx.commit()?;
        Ok(())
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

    /// Calls `changed` whenever another window with this profile changes a setting (this one
    /// does as well, now and then), with true, or has a word for this one ([`Profile::words`]),
    /// with false. Ends when `changed` returns false.
    pub fn watch(&self, changed: impl Fn(bool) -> bool + Send + 'static) {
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
            let (mut seen, mut known) = (version(), all());
            // (It may have been told something before this began.)
            if has_words() && !changed(false) {
                return;
            }
            loop {
                nudge::pause(bell.as_ref(), WATCH_EVERY);
                let now = version();
                if now.is_none() || now == seen {
                    continue;
                }
                // (If it can't be read now, then the next time.)
                let new = all();
                if new.is_none() {
                    continue;
                }
                seen = now;
                if new != known {
                    known = new;
                    if !changed(true) {
                        return;
                    }
                }
                if has_words() && !changed(false) {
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
        tx.execute("DELETE FROM downloads WHERE win = ?1", [win])?;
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
                                        validator, place, have, win)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)",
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
                ],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// This window's list of downloads, newest first.
    pub fn downloads(&self) -> Result<Vec<Item>, ProfileError> {
        let mut stmt = self
            .conn
            .prepare("SELECT name, origin, url, path, received, total, state, finished, who, site, top, validator, place, have FROM downloads WHERE win = ?1 ORDER BY pos")?;
        let rows = stmt.query_map([self.own()?], |r| {
            let name: String = r.get(0)?;
            let total = r.get::<_, Option<i64>>(5)?.map(|t| t.max(0) as u64);
            // (What was damaged can't go on, and starts over.)
            let version = r.get::<_, Option<String>>(11).ok().flatten().and_then(|v| Validator::parse(&v));
            let place = r.get::<_, Option<String>>(12).ok().flatten();
            let have = r.get::<_, Option<i64>>(13).ok().flatten().and_then(|n| u64::try_from(n).ok()).filter(|&n| n > 0);
            let part = version.zip(place).zip(have).map(|((validator, place), have)| Partial { validator, place, have, total });
            Ok(Item {
                part,
                id: DownloadId(0),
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
                    "INSERT INTO session_groups (win, ws, pos, name, collapsed) VALUES (?1, ?2, ?3, ?4, ?5)",
                    params![win, w as i64, g as i64, grp.name, grp.collapsed],
                )?;
            }
            for (i, t) in ws.tabs.iter().enumerate() {
                put_tab(w as i64, i, t)?;
            }
        }
        tx.commit()?;
        self.saved = Some(session.clone());
        Ok(true)
    }

    /// What a window saved last, if it did.
    pub(crate) fn session_of(&self, win: i64) -> Result<Option<Session>, ProfileError> {
        let workspaces_n: i64 = self.conn.query_row("SELECT COUNT(*) FROM session_workspaces WHERE win = ?1", [win], |r| r.get(0))?;
        if workspaces_n == 0 {
            return Ok(None);
        }
        let tabs = |ws: i64| -> Result<Vec<SessionTab>, ProfileError> {
            let mut stmt =
                self.conn.prepare("SELECT title, history, cursor, grp, muted FROM session_tabs WHERE win = ?1 AND ws = ?2 ORDER BY pos")?;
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
        let mut stmt = self.conn.prepare("SELECT pos, name, active, split FROM session_workspaces WHERE win = ?1 ORDER BY pos")?;
        let rows: Vec<(i64, String, Option<i64>, Option<i64>)> =
            stmt.query_map([win], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?.collect::<Result<_, _>>()?;
        for (pos, name, active, split) in rows {
            let mut gs = self.conn.prepare("SELECT name, collapsed FROM session_groups WHERE win = ?1 AND ws = ?2 ORDER BY pos")?;
            let groups =
                gs.query_map([win, pos], |r| Ok(SessionGroup { name: r.get(0)?, collapsed: r.get(1)? }))?.collect::<Result<_, _>>()?;
            workspaces.push(SessionWorkspace {
                name,
                groups,
                tabs: tabs(pos)?,
                active: active.map(|a| a.max(0) as usize),
                split: split.map(|a| a.max(0) as usize),
            });
        }
        let active_workspace: i64 =
            self.conn.query_row("SELECT active_workspace FROM windows WHERE id = ?1", [win], |r| r.get(0)).unwrap_or(0);
        Ok(Some(Session { essentials: tabs(-1)?, workspaces, active_workspace: active_workspace.max(0) as usize }))
    }

    /// The browser to start with: the session of window `win` with stored history and
    /// bookmarks, or the first-run demo session.
    pub(crate) fn load_browser(&mut self, win: i64) -> Browser {
        let history = self.history().unwrap_or_default();
        let bookmarks = self.bookmarks().unwrap_or_default();
        match self.session_of(win) {
            Ok(Some(s)) => {
                self.saved = Some(s.clone());
                Browser::from_session(s, history, bookmarks)
            }
            Ok(None) => {
                // First run: the demo session, with its seed history and bookmarks stored.
                let mut b = Browser::with_demo_session();
                let seed: Vec<ProfileChange> = b
                    .history
                    .iter()
                    .rev()
                    .map(|e| ProfileChange::Visit(e.clone()))
                    .chain(b.bookmarks.iter().rev().map(|e| ProfileChange::Bookmark(e.clone(), true)))
                    .collect();
                if history.is_empty() && bookmarks.is_empty() {
                    let _ = self.apply(&seed);
                } else {
                    b.history = history;
                    b.bookmarks = bookmarks;
                }
                b
            }
            Err(e) => {
                tracing::warn!(error = %e, "couldn't read the saved session; starting fresh");
                Browser::with_demo_session()
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn history_bookmarks_and_session_survive_reopening() {
        let dir = std::env::temp_dir().join(format!("oxide-profile-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (session, url) = {
            let mut p = Profile::open(&dir).unwrap();
            let mut b = p.begin(crate::windows::Start::User { restore: true }).unwrap().unwrap().browser;
            assert!(!b.history.is_empty(), "first run seeds the demo history");
            let id = b.open_tab("https://example.com/page");
            b.set_bookmark("https://example.com/page", "Example page", true);
            let visit = HistoryEntry { url: "https://example.com/page".into(), title: "Example page".into() };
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
        assert_eq!(b.bookmarks[0].url, url);
        assert_eq!(b.history[0].url, url, "most recent visit first");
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
        std::thread::sleep(WATCH_EVERY / 2);
        // What isn't a setting wakes nobody.
        here.apply(&[ProfileChange::Visit(HistoryEntry { url: "https://a.test/".into(), title: "A".into() })]).unwrap();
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
        assert_eq!(p.bookmarks().unwrap()[0].url, "https://old.example/");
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
}
