//! Windows that share a profile. Each is a process of its own and keeps its own open tabs and
//! downloads in `browser.db`, under a number.
//!
//! - **Whose is what:** a window holds a lock on `Windows/<number>.lock` for as long as it
//!   runs; the system lets go of it however the process ends. Tabs whose window isn't running
//!   belong to nobody, and the next start may take them. Taking happens in one transaction
//!   that keeps others from writing, so no two windows take the same.
//! - **What comes back:** all windows that were open to the end, whether they were closed or
//!   killed. Closing the last one takes a moment for each, so those closed shortly before it
//!   ([`TOGETHER`]) count as well. One the user closed while others went on is done with.
//! - **Words between them** ([`Word`]) are rows for the window they are for. Only programs of
//!   the user can write there, but what is in them is checked like anything from outside.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use rusqlite::{Transaction, TransactionBehavior, params};
use url::Url;

use crate::Browser;
use crate::downloads::{DownloadId, Item};
use crate::profile::{News, Profile, ProfileError, now_ms, since_ms, stamp};
use crate::session::Session;

/// Windows that were closed within so long of the last one were closed with it.
const TOGETHER: i64 = 60_000;
/// How long a window has to take a link from another program.
const ANSWER: Duration = Duration::from_secs(4);
/// The longest address that is taken from another program.
const MAX_LINK: usize = 32 << 10;

/// How a window comes to be.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Start {
    /// The user started Oxide. `restore`: the tabs of last time come back.
    User { restore: bool },
    /// Another one starts it for the tabs it once had.
    Again(i64),
}

/// Where a window is: the place it has when it isn't maximized, in physical pixels. `x` and
/// `y` are those of its frame, `w` and `h` the size of what is in it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Place {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
    pub maximized: bool,
}

impl Place {
    /// How far a further window is from the one used last.
    const STEP: i32 = 32;

    fn text(self) -> String {
        format!("{} {} {} {} {}", self.x, self.y, self.w, self.h, u8::from(self.maximized))
    }

    /// (Anything odd that is stored counts as none.)
    fn read(s: &str) -> Option<Self> {
        let n: Vec<i32> = s.split(' ').map(|n| n.parse().ok()).collect::<Option<_>>()?;
        let &[x, y, w, h, maximized] = n.as_slice() else { return None };
        let (place, size) = (-100_000..=100_000, 200..=20_000);
        let fine = place.contains(&x) && place.contains(&y) && size.contains(&w) && size.contains(&h) && (0..=1).contains(&maximized);
        fine.then_some(Self { x, y, w, h, maximized: maximized == 1 })
    }
}

/// A window's beginning.
pub struct Begun {
    /// Where it was, or where one like it goes.
    pub place: Option<Place>,
    pub browser: Browser,
    /// It has nothing from before: other windows are open and have theirs.
    pub new: bool,
    /// Windows that should come back too, each in a process of its own.
    pub more: Vec<i64>,
}

/// What one window tells another.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Word {
    /// Another program opens this.
    Open(Url),
    /// Another window sends tabs, noted under this number.
    Take(i64),
    /// Those tabs, as [`Profile::words`] has read them.
    Tabs(Box<Session>),
    /// All windows close.
    Close,
    /// The user does something to its downloads, in the list that all windows show.
    Download(Order),
    /// Cookies and what sites keep were deleted, those since then or all (`None`), or what
    /// is kept of pages to show them faster.
    Cleared(What, Option<SystemTime>),
    /// All that one site keeps was deleted.
    ClearedSite(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum What {
    SiteData,
    Cache,
    /// The history: what a window keeps of it to bring closed tabs back goes too.
    History,
}

/// What is to happen to a download in the window that has it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Order {
    Cancel(DownloadId),
    Retry(DownloadId),
    Forget(DownloadId),
    /// Those that finished since then (`None`: all).
    ForgetSince(Option<SystemTime>),
}

impl Order {
    fn text(self) -> String {
        match self {
            Order::Cancel(id) => format!("cancel {}", id.0),
            Order::Retry(id) => format!("retry {}", id.0),
            Order::Forget(id) => format!("forget {}", id.0),
            Order::ForgetSince(t) => format!("since {}", since_ms(t).max(0)),
        }
    }

    fn read(s: &str) -> Option<Self> {
        let (what, n) = s.split_once(' ')?;
        let n: u64 = n.parse().ok()?;
        Some(match what {
            "cancel" => Order::Cancel(DownloadId(n)),
            "retry" => Order::Retry(DownloadId(n)),
            "forget" => Order::Forget(DownloadId(n)),
            "since" => Order::ForgetSince(SystemTime::UNIX_EPOCH.checked_add(Duration::from_millis(n)).filter(|_| n > 0)),
            _ => return None,
        })
    }
}

/// The number of a window, for as long as it runs.
pub(crate) struct Held {
    pub(crate) id: i64,
    _lock: Option<std::fs::File>,
}

/// A window in the profile.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Row {
    id: i64,
    /// When its tabs were saved last, when the user was last in it, and when they closed it.
    saved: i64,
    used: i64,
    closed: Option<i64>,
    live: bool,
    /// Written down a moment ago for tabs that move, and not yet begun by any process.
    parked: bool,
}

/// How long a window written down for tabs is left alone until it has begun.
const PARKED: i64 = 60_000;

/// An address from another program, if it is one that a browser is given: of the web, and
/// nothing of Oxide's own.
pub fn link_from_outside(s: &str) -> Option<Url> {
    let s = s.trim();
    let url = (s.len() <= MAX_LINK).then(|| Url::parse(s).ok()).flatten()?;
    (matches!(url.scheme(), "http" | "https") && url.host_str().is_some_and(|h| !h.is_empty())).then_some(url)
}

/// For a process with a private window, before it does anything else: what its pages log is
/// told to nobody, and Windows keeps no picture of its memory if it crashes. Both count for its
/// page processes as well.
pub fn leave_no_reports() {
    // SAFETY: the program has just started, and has no other thread.
    unsafe { std::env::set_var("OXIDE_LOG", "off") };
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::Diagnostics::Debug::{SEM_FAILCRITICALERRORS, SEM_NOGPFAULTERRORBOX, SetErrorMode};
        // SAFETY: a plain call. (Those who are started inherit it.)
        unsafe { SetErrorMode(SEM_FAILCRITICALERRORS | SEM_NOGPFAULTERRORBOX) };
    }
}

fn lock_path(dir: &Path, id: i64) -> PathBuf {
    dir.join("Windows").join(format!("{id}.lock"))
}

/// Whether a window runs. Only within a transaction that writes: a look holds its lock for
/// an instant, and another look would take that for the window.
fn is_live(dir: &Path, me: Option<i64>, id: i64) -> bool {
    if me == Some(id) {
        return true;
    }
    if dir.as_os_str().is_empty() {
        return false;
    }
    match std::fs::OpenOptions::new().read(true).write(true).open(lock_path(dir, id)) {
        Ok(f) => matches!(f.try_lock(), Err(std::fs::TryLockError::WouldBlock)),
        // (Nothing else keeps anyone from its file.)
        Err(e) => e.kind() != std::io::ErrorKind::NotFound,
    }
}

impl Held {
    /// For a second connection of the window that has the lock.
    pub(crate) fn without_lock(id: i64) -> Self {
        Held { id, _lock: None }
    }
}

fn hold(dir: &Path, id: i64) -> Result<Held, ProfileError> {
    if dir.as_os_str().is_empty() {
        return Ok(Held { id, _lock: None });
    }
    let path = lock_path(dir, id);
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d)?;
    }
    let file = std::fs::OpenOptions::new().read(true).write(true).create(true).truncate(false).open(path)?;
    file.try_lock().map_err(std::io::Error::from)?;
    Ok(Held { id, _lock: Some(file) })
}

/// What is to become of windows that don't run, as the user starts Oxide.
#[derive(Debug, Default, PartialEq, Eq)]
struct Plan {
    /// These come back, the one used last first.
    back: Vec<i64>,
    gone: Vec<i64>,
}

fn plan(rows: &[Row], restore: bool, now: i64) -> Plan {
    let any_live = rows.iter().any(|r| r.live);
    let mut dead: Vec<Row> = rows.iter().filter(|r| !r.live && !r.parked).copied().collect();
    dead.sort_by_key(|r| std::cmp::Reverse((r.used, r.saved, r.id)));
    let end = dead.iter().map(|r| r.closed.unwrap_or(r.saved)).max().unwrap_or(0);
    let mut plan = Plan::default();
    for r in dead {
        let with_last = r.closed.is_none_or(|c| c >= end - TOGETHER);
        let back = match (restore, any_live) {
            (true, false) => with_last,
            // Something ended it. (One the user has just closed may be the first of all.)
            (true, true) => r.closed.is_none(),
            // Of the last one come what isn't tabs, like the names of its workspaces.
            (false, false) => plan.back.is_empty(),
            (false, true) => false,
        };
        if back {
            plan.back.push(r.id);
        } else if !(restore && any_live && r.closed.is_some_and(|c| c >= now - TOGETHER)) {
            plan.gone.push(r.id);
        }
    }
    plan
}

fn rows(tx: &Transaction, dir: &Path, me: Option<i64>) -> Result<Vec<Row>, ProfileError> {
    let mut stmt = tx.prepare("SELECT id, saved, used, closed, pid IS NULL AND used = 0 AND saved >= ?1 FROM windows")?;
    let all = stmt.query_map([now_ms() - PARKED], |r| {
        Ok(Row { id: r.get(0)?, saved: r.get(1)?, used: r.get(2)?, closed: r.get(3)?, live: false, parked: r.get(4)? })
    })?;
    let mut all = all.collect::<Result<Vec<_>, _>>()?;
    all.iter_mut().for_each(|r| r.live = is_live(dir, me, r.id));
    Ok(all)
}

/// Where each window was.
fn places(tx: &Transaction) -> Result<Vec<(i64, Option<Place>)>, ProfileError> {
    let mut stmt = tx.prepare("SELECT id, place FROM windows")?;
    let all = stmt.query_map([], |r| Ok((r.get(0)?, r.get::<_, Option<String>>(1)?.as_deref().and_then(Place::read))))?;
    Ok(all.collect::<Result<_, _>>()?)
}

/// Forgets a window that doesn't run. Its downloads stay, for another one to take, and so do
/// links on their way to it: who sent them sees that nobody took them.
fn forget(tx: &Transaction, dir: &Path, id: i64) -> Result<(), ProfileError> {
    tx.execute("DELETE FROM windows WHERE id = ?1", [id])?;
    for table in ["session_workspaces", "session_groups", "session_tabs"] {
        tx.execute(&format!("DELETE FROM {table} WHERE win = ?1"), [id])?;
    }
    if !dir.as_os_str().is_empty() {
        let _ = std::fs::remove_file(lock_path(dir, id));
    }
    Ok(())
}

/// Takes the downloads of a window that doesn't run off its list. Returns the unfinished
/// files that are left of them.
fn forget_downloads(tx: &Transaction, win: i64, since: i64) -> Result<Vec<String>, ProfileError> {
    // (What was cut off ended when its window was last heard of.)
    let which = "FROM downloads WHERE win = ?1 AND COALESCE(finished, (SELECT saved FROM windows WHERE id = win), ?2) >= ?2";
    let mut stmt = tx.prepare(&format!("SELECT path {which} AND state <> 'done' AND path IS NOT NULL"))?;
    let parts = stmt.query_map([win, since], |r| r.get::<_, String>(0))?.flatten().collect();
    tx.execute(&format!("DELETE {which}"), [win, since])?;
    Ok(parts)
}

/// Puts downloads of other windows after those of `me`: `which` says whose.
fn adopt_downloads(tx: &Transaction, me: i64, which: &str, by: impl rusqlite::Params) -> Result<(), ProfileError> {
    let mut stmt = tx.prepare(&format!("SELECT rowid FROM downloads WHERE {which} ORDER BY win, pos"))?;
    let theirs = stmt.query_map(by, |r| r.get::<_, i64>(0))?.collect::<Result<Vec<_>, _>>()?;
    let last: i64 = tx.query_row("SELECT COALESCE(MAX(pos), -1) FROM downloads WHERE win = ?1", [me], |r| r.get(0))?;
    for (n, row) in theirs.into_iter().enumerate() {
        tx.execute("UPDATE downloads SET win = ?1, pos = ?2 WHERE rowid = ?3", [me, last + 1 + n as i64, row])?;
    }
    Ok(())
}

impl Profile {
    fn writing(&mut self) -> Result<Transaction<'_>, ProfileError> {
        Ok(self.conn.transaction_with_behavior(TransactionBehavior::Immediate)?)
    }

    fn me(&self) -> Option<i64> {
        self.window.as_ref().map(|w| w.id)
    }

    /// Makes this process a window of the profile, with what was open before if it is its
    /// turn to have that. `None`: the tabs it is started for are gone, or another has them.
    pub fn begin(&mut self, how: Start) -> Result<Option<Begun>, ProfileError> {
        let dir = self.dir.clone();
        let now = now_ms();
        let tx = self.writing()?;
        let rows = rows(&tx, &dir, None)?;
        let first = rows.is_empty();
        // (Read before windows that are gone are forgotten.)
        let places = places(&tx)?;
        let mut plan = match how {
            Start::Again(id) if rows.iter().any(|r| r.id == id && !r.live) => Plan { back: vec![id], gone: Vec::new() },
            Start::Again(_) => return Ok(None),
            Start::User { restore } => plan(&rows, restore, now),
        };
        for &id in &plan.gone {
            forget(&tx, &dir, id)?;
        }
        // From now on they aren't closed: another start doesn't take them for old ones.
        for id in &plan.back {
            tx.execute("UPDATE windows SET closed = NULL WHERE id = ?1", [id])?;
        }
        let new = plan.back.is_empty();
        let id = if new {
            tx.execute("INSERT INTO windows DEFAULT VALUES", [])?;
            tx.last_insert_rowid()
        } else {
            plan.back.remove(0)
        };
        let held = hold(&dir, id)?;
        // A window that comes back has its own place, and so has the first one of a start
        // that brings no tabs back: that of the window used last. Beside others it is a step
        // down and to the right of theirs.
        let of = |id: i64| places.iter().find(|p| p.0 == id).and_then(|p| p.1);
        let last = |live: bool| rows.iter().filter(|r| r.live || !live).max_by_key(|r| r.used).and_then(|r| of(r.id));
        let place = if !new {
            of(id)
        } else if rows.iter().any(|r| r.live) {
            last(true).map(|p| Place { x: p.x.saturating_add(Place::STEP), y: p.y.saturating_add(Place::STEP), maximized: false, ..p })
        } else {
            last(false)
        };
        tx.execute("UPDATE windows SET pid = ?2, used = ?3, saved = MAX(saved, ?3) WHERE id = ?1", params![id, std::process::id(), now])?;
        tx.execute("DELETE FROM inbox WHERE win = ?1 AND what = 'close'", [id])?;
        // Downloads of windows that are gone go on in this one's list.
        adopt_downloads(&tx, id, "win NOT IN (SELECT id FROM windows)", [])?;
        tx.commit()?;
        self.window = Some(held);
        let browser = if new && !first { self.new_window(&rows) } else { self.load_browser(id) };
        Ok(Some(Begun { place, browser, new: new && !first, more: plan.back }))
    }

    /// A window beside others: with their pinned tabs, and an empty one.
    fn new_window(&self, rows: &[Row]) -> Browser {
        let last = rows.iter().filter(|r| r.live).max_by_key(|r| r.used);
        let essentials = last.and_then(|r| self.session_of(r.id).ok().flatten()).map(|s| s.essentials).unwrap_or_default();
        let session = Session { essentials, ..Session::default() };
        Browser::from_session(session, self.history().unwrap_or_default(), self.bookmarks().unwrap_or_default())
    }

    /// Notes where this window is.
    pub fn set_place(&self, place: Place) {
        if let Some(id) = self.me()
            && let Err(e) = self.conn.execute("UPDATE windows SET place = ?2 WHERE id = ?1", params![id, place.text()])
        {
            tracing::debug!(error = %e, "couldn't note where the window is");
        }
    }

    /// The user is in this window now.
    pub fn used(&self) {
        if let Some(id) = self.me()
            && let Err(e) = self.conn.execute("UPDATE windows SET used = ?2 WHERE id = ?1", [id, now_ms()])
        {
            tracing::debug!(error = %e, "couldn't note which window is used");
        }
    }

    /// The user has closed this window, alone.
    pub fn closed(&self) {
        if let Some(id) = self.me()
            && let Err(e) = self.conn.execute("UPDATE windows SET closed = ?2 WHERE id = ?1", [id, now_ms()])
        {
            tracing::warn!(error = %e, "couldn't note that the window was closed");
        }
    }

    /// The history is cleared: what windows that don't run have of it goes too, and their
    /// downloads since `since`. `ending`: this is the last window, and they come back next
    /// time, so their tabs stay, without the pages before.
    pub fn forget_others(&mut self, since: Option<SystemTime>, ending: bool) -> Result<(), ProfileError> {
        let (dir, me) = (self.dir.clone(), self.me());
        let since = since_ms(since);
        let mut parts: Vec<String> = Vec::new();
        let tx = self.writing()?;
        // (At the very end the others are done, even if their processes haven't gone yet.)
        for r in rows(&tx, &dir, me)?.into_iter().filter(|r| if ending { Some(r.id) != me } else { !r.live }) {
            parts.extend(forget_downloads(&tx, r.id, since)?);
            if !ending && r.closed.is_some() {
                forget(&tx, &dir, r.id)?;
                continue;
            }
            let mut stmt = tx.prepare("SELECT ws, pos, history, cursor FROM session_tabs WHERE win = ?1")?;
            let tabs = stmt.query_map([r.id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?;
            for (ws, pos, history, cursor) in tabs.collect::<Result<Vec<(i64, i64, String, i64)>, _>>()? {
                let now = history.split('\n').nth(cursor.max(0) as usize).unwrap_or_default();
                tx.execute(
                    "UPDATE session_tabs SET history = ?4, cursor = 0 WHERE win = ?1 AND ws = ?2 AND pos = ?3",
                    params![r.id, ws, pos, now],
                )?;
            }
        }
        tx.execute("DELETE FROM inbox WHERE win NOT IN (SELECT id FROM windows)", [])?;
        stamp(&tx, News::Downloads)?;
        tx.commit()?;
        oxide_net::schema::settle(&self.conn);
        parts.into_iter().map(PathBuf::from).for_each(|p| crate::downloads::remove_part(&p));
        Ok(())
    }

    /// Writes `session` down as that of a window which doesn't run yet, at `place`.
    fn park(&mut self, session: &Session, place: Option<Place>) -> Result<(i64, Held), ProfileError> {
        let dir = self.dir.clone();
        let tx = self.writing()?;
        tx.execute("INSERT INTO windows (saved, place) VALUES (?1, ?2)", params![now_ms(), place.map(|p| p.text())])?;
        let id = tx.last_insert_rowid();
        crate::profile::write_session(&tx, id, session)?;
        // (Held before anyone can see it, it isn't a window that is gone, which another start
        // could bring back or forget.)
        let held = hold(&dir, id)?;
        tx.commit()?;
        Ok((id, held))
    }

    /// The window of this profile that runs in the process `pid`, and is not this one.
    pub fn window_of(&mut self, pid: u32) -> Result<Option<i64>, ProfileError> {
        for r in self.others()? {
            let its: Option<u32> = self.conn.query_row("SELECT pid FROM windows WHERE id = ?1", [r.id], |r| r.get(0))?;
            if its == Some(pid) {
                return Ok(Some(r.id));
            }
        }
        Ok(None)
    }

    /// The other window the user was in last.
    pub fn other_window(&mut self) -> Result<Option<i64>, ProfileError> {
        for r in self.others()? {
            let pid: Option<u32> = self.conn.query_row("SELECT pid FROM windows WHERE id = ?1", [r.id], |r| r.get(0))?;
            if pid.is_some() {
                return Ok(Some(r.id));
            }
        }
        Ok(None)
    }

    /// Gives tabs to the window `to`. True only if it has taken them: else they stay here.
    pub fn hand_tabs(&mut self, to: i64, session: &Session) -> Result<bool, ProfileError> {
        // (The window stands still for as long.)
        self.hand_tabs_within(to, session, Duration::from_secs(1))
    }

    pub(crate) fn hand_tabs_within(&mut self, to: i64, session: &Session, wait: Duration) -> Result<bool, ProfileError> {
        let (parcel, _held) = self.park(session, None)?;
        let taken = self.offer(to, parcel, wait);
        if !matches!(taken, Ok(true)) {
            self.unpark(parcel)?;
        }
        taken
    }

    /// Says that `parcel` is there for `to`, and waits for it to be taken. Unless this says
    /// so, it can't be any more.
    fn offer(&mut self, to: i64, parcel: i64, wait: Duration) -> Result<bool, ProfileError> {
        let pid: Option<u32> = self.conn.query_row("SELECT pid FROM windows WHERE id = ?1", [to], |r| r.get(0)).unwrap_or(None);
        nudge::let_come_forward(pid);
        let id = self.say(to, &Word::Take(parcel))?;
        let until = Instant::now() + wait;
        loop {
            let waits = self.conn.query_row("SELECT EXISTS (SELECT 1 FROM inbox WHERE id = ?1)", [id], |r| r.get::<_, bool>(0));
            if !matches!(waits, Ok(true)) || Instant::now() >= until {
                // Whoever deletes it has it: this one now, or that window a moment ago.
                return Ok(self.conn.execute("DELETE FROM inbox WHERE id = ?1", [id])? == 0);
            }
            std::thread::sleep(Duration::from_millis(15));
        }
    }

    /// Takes back tabs that were written down and are not wanted there.
    pub fn unpark(&mut self, parcel: i64) -> Result<(), ProfileError> {
        let dir = self.dir.clone();
        let tx = self.writing()?;
        forget(&tx, &dir, parcel)?;
        tx.commit()?;
        Ok(())
    }

    /// Writes down the window that is to have these tabs; whoever starts it with this number
    /// has them.
    pub fn new_window_with(&mut self, session: &Session, place: Option<Place>) -> Result<i64, ProfileError> {
        Ok(self.park(session, place)?.0)
    }

    /// Has another window do something with one of its downloads. If that window doesn't run,
    /// what it had comes back, for this one to go on with.
    pub fn order(&mut self, win: i64, order: Order) -> Result<Vec<Item>, ProfileError> {
        let (dir, me) = (self.dir.clone(), self.me().ok_or(ProfileError::NoWindow)?);
        // (All at once: a third window may be asked the same.)
        let tx = self.writing()?;
        if rows(&tx, &dir, Some(me))?.iter().any(|r| r.live && r.id == win) {
            tx.commit()?;
            self.say(win, &Word::Download(order))?;
            return Ok(Vec::new());
        }
        let items = Self::downloads_in(&tx, "win = ?1", win)?;
        // (Until this window saves its list, they stay in it under other places.)
        adopt_downloads(&tx, me, "win = ?1", [win])?;
        tx.commit()?;
        Ok(items)
    }

    /// Tells all other windows that something was deleted, of which they may have some.
    pub fn tell_cleared(&mut self, what: What, since: Option<SystemTime>) -> Result<(), ProfileError> {
        self.tell_all(&Word::Cleared(what, since))
    }

    /// The same of all that one site keeps.
    pub fn tell_cleared_site(&mut self, site: &str) -> Result<(), ProfileError> {
        self.tell_all(&Word::ClearedSite(site.to_string()))
    }

    fn tell_all(&mut self, word: &Word) -> Result<(), ProfileError> {
        for r in self.others()? {
            self.say(r.id, word)?;
        }
        Ok(())
    }

    /// Takes the downloads that finished since then off the lists of all other windows.
    pub fn forget_downloads(&mut self, since: Option<SystemTime>) -> Result<(), ProfileError> {
        for r in self.others()? {
            self.say(r.id, &Word::Download(Order::ForgetSince(since)))?;
        }
        let (dir, me) = (self.dir.clone(), self.me());
        let tx = self.writing()?;
        let mut parts = Vec::new();
        for r in rows(&tx, &dir, me)?.into_iter().filter(|r| !r.live) {
            parts.extend(forget_downloads(&tx, r.id, since_ms(since))?);
        }
        stamp(&tx, News::Downloads)?;
        tx.commit()?;
        oxide_net::schema::settle(&self.conn);
        parts.into_iter().map(PathBuf::from).for_each(|p| crate::downloads::remove_part(&p));
        Ok(())
    }

    /// Windows of this profile that run, but this one: the one used last first.
    fn others(&mut self) -> Result<Vec<Row>, ProfileError> {
        let (dir, me) = (self.dir.clone(), self.me());
        let tx = self.writing()?;
        let mut all = rows(&tx, &dir, me)?;
        all.retain(|r| r.live && Some(r.id) != me);
        all.sort_by_key(|r| std::cmp::Reverse((r.used, r.id)));
        Ok(all)
    }

    fn say(&self, to: i64, word: &Word) -> Result<i64, ProfileError> {
        let (what, url) = match word {
            Word::Open(u) => ("open", Some(u.to_string())),
            Word::Take(parcel) => ("tabs", Some(parcel.to_string())),
            Word::Tabs(_) => ("", None),
            Word::Close => ("close", None),
            Word::Download(order) => ("download", Some(order.text())),
            Word::Cleared(What::SiteData, t) => ("site data", Some(since_ms(*t).max(0).to_string())),
            Word::ClearedSite(site) => ("a site's data", Some(site.clone())),
            Word::Cleared(What::Cache, t) => ("cache", Some(since_ms(*t).max(0).to_string())),
            Word::Cleared(What::History, t) => ("history", Some(since_ms(*t).max(0).to_string())),
        };
        self.conn.execute("INSERT INTO inbox (win, what, url) VALUES (?1, ?2, ?3)", params![to, what, url])?;
        let id = self.conn.last_insert_rowid();
        nudge::wake(&self.dir, to);
        Ok(id)
    }

    /// Asks all other windows to close, private ones too, and waits up to `wait` until they have.
    pub fn close_others(&mut self, wait: Duration) {
        nudge::end_private(&self.dir);
        let until = Instant::now() + wait;
        let tell = |e: &ProfileError| tracing::warn!(error = %e, "couldn't ask the other windows to close");
        let others = self.others().inspect_err(tell).unwrap_or_default();
        for r in &others {
            let _ = self.say(r.id, &Word::Close).inspect_err(tell);
        }
        while Instant::now() < until && (self.others().is_ok_and(|o| !o.is_empty()) || nudge::any_private(&self.dir)) {
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// For a private window, of which the profile knows nothing: calls `close` once all windows
    /// are to close.
    pub fn watch_private(&self, close: impl FnOnce() + Send + 'static) {
        nudge::private(&self.dir, close);
    }

    /// What other windows and programs have told this one since it was last asked.
    pub fn words(&mut self) -> Result<Vec<Word>, ProfileError> {
        let Some(id) = self.me() else { return Ok(Vec::new()) };
        // (Most looks find nothing: they shouldn't keep others from writing.)
        if !has_words(&self.conn, id) {
            return Ok(Vec::new());
        }
        let dir = self.dir.clone();
        let tx = self.writing()?;
        let mut words: Vec<Word> = {
            let mut stmt = tx.prepare("SELECT what, url FROM inbox WHERE win = ?1 ORDER BY id")?;
            let all = stmt.query_map([id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?)))?;
            // (A row that is damaged says nothing.)
            all.flatten()
                .filter_map(|(what, url)| match what.as_str() {
                    "open" => link_from_outside(&url?).map(Word::Open),
                    "tabs" => url?.parse().ok().map(Word::Take),
                    "close" => Some(Word::Close),
                    "download" => Order::read(&url?).map(Word::Download),
                    "a site's data" => url.map(Word::ClearedSite),
                    "site data" | "cache" | "history" => {
                        let n: u64 = url?.parse().ok()?;
                        let since = SystemTime::UNIX_EPOCH.checked_add(Duration::from_millis(n)).filter(|_| n > 0);
                        let what = match what.as_str() {
                            "cache" => What::Cache,
                            "history" => What::History,
                            _ => What::SiteData,
                        };
                        Some(Word::Cleared(what, since))
                    }
                    _ => None,
                })
                .collect()
        };
        // Tabs that are sent are read now: what says so and they themselves go together.
        for word in &mut words {
            if let Word::Take(parcel) = *word
                && let Some(session) = crate::profile::session_in(&tx, parcel)?
            {
                forget(&tx, &dir, parcel)?;
                *word = Word::Tabs(Box::new(session));
            }
        }
        words.retain(|w| !matches!(w, Word::Take(_)));
        tx.execute("DELETE FROM inbox WHERE win = ?1", [id])?;
        tx.commit()?;
        Ok(words)
    }

    /// Gives a link from another program to the window the user was in last. False if none is
    /// open, or if it doesn't answer: then the link needs a window of its own.
    pub fn hand_over(&mut self, url: &Url) -> Result<bool, ProfileError> {
        self.hand_over_within(url, ANSWER)
    }

    fn hand_over_within(&mut self, url: &Url, wait: Duration) -> Result<bool, ProfileError> {
        let Some(to) = self.others()?.first().copied() else { return Ok(false) };
        let pid: Option<u32> = self.conn.query_row("SELECT pid FROM windows WHERE id = ?1", [to.id], |r| r.get(0)).unwrap_or(None);
        nudge::let_come_forward(pid);
        let id = self.say(to.id, &Word::Open(url.clone()))?;
        let until = Instant::now() + wait;
        loop {
            let waits: bool = self.conn.query_row("SELECT EXISTS (SELECT 1 FROM inbox WHERE id = ?1)", [id], |r| r.get(0))?;
            if !waits {
                return Ok(true);
            }
            if Instant::now() >= until {
                // Whoever deletes it has it: this one now, or that window a moment ago.
                return Ok(self.conn.execute("DELETE FROM inbox WHERE id = ?1", [id])? == 0);
            }
            std::thread::sleep(Duration::from_millis(15));
        }
    }
}

pub(crate) fn has_words(conn: &rusqlite::Connection, id: i64) -> bool {
    conn.query_row("SELECT EXISTS (SELECT 1 FROM inbox WHERE win = ?1)", [id], |r| r.get(0)).unwrap_or(false)
}

/// Wakes a window that watches the profile, so that it needn't look all the time. Without it
/// everything still arrives, up to a second later.
pub(crate) mod nudge {
    use std::path::Path;
    use std::time::Duration;

    #[cfg(windows)]
    mod system {
        use super::*;
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
        use windows_sys::Win32::System::Threading::{CreateEventW, EVENT_MODIFY_STATE, OpenEventW, SetEvent, WaitForSingleObject};

        /// One name for one window: the folder may be written in several ways.
        fn name(dir: &Path, id: i64) -> Option<Vec<u16>> {
            let real = std::fs::canonicalize(dir).ok()?;
            let hash =
                real.as_os_str().encode_wide().fold(0xcbf2_9ce4_8422_2325u64, |h, c| (h ^ u64::from(c)).wrapping_mul(0x0100_0000_01b3));
            Some(format!("Local\\oxide-window-{hash:016x}-{id}").encode_utf16().chain([0]).collect())
        }

        pub struct Bell(HANDLE);

        // SAFETY: an event may be used on any thread, and is closed once.
        unsafe impl Send for Bell {}

        impl Bell {
            pub fn new(dir: &Path, id: i64) -> Option<Self> {
                let name = name(dir, id)?;
                // SAFETY: the name ends with a zero; the handle is this one's.
                let h = unsafe { CreateEventW(std::ptr::null(), 0, 0, name.as_ptr()) };
                (!h.is_null()).then_some(Self(h))
            }

            /// Waits until it rings, or so long. False if it can't.
            pub fn wait(&self, most: Duration) -> bool {
                // SAFETY: the handle is open.
                let r = unsafe { WaitForSingleObject(self.0, most.as_millis() as u32) };
                if r == WAIT_OBJECT_0 {
                    // However often it rings, there is a pause between two looks.
                    std::thread::sleep(Duration::from_millis(5));
                }
                r != u32::MAX
            }
        }

        impl Drop for Bell {
            fn drop(&mut self) {
                // SAFETY: see above.
                unsafe { CloseHandle(self.0) };
            }
        }

        pub fn wake(dir: &Path, id: i64) -> bool {
            let Some(name) = name(dir, id) else { return false };
            // SAFETY: the name ends with a zero, and the handle is closed once.
            unsafe {
                let h = OpenEventW(EVENT_MODIFY_STATE, 0, name.as_ptr());
                if !h.is_null() {
                    SetEvent(h);
                    CloseHandle(h);
                }
                !h.is_null()
            }
        }

        /// One name for all private windows of a profile. It is there as long as one of them is.
        fn private_name(dir: &Path) -> Option<Vec<u16>> {
            name(dir, 0)
        }

        pub fn private(dir: &Path, close: impl FnOnce() + Send + 'static) {
            let Some(name) = private_name(dir) else { return };
            // SAFETY: the name ends with a zero. (Once it is set it stays so, for all of them.)
            let bell = Bell(unsafe { CreateEventW(std::ptr::null(), 1, 0, name.as_ptr()) });
            if bell.0.is_null() {
                return;
            }
            let wait = move || {
                // (The handle goes with the process.)
                let bell = std::mem::ManuallyDrop::new(bell);
                // SAFETY: the handle is open.
                if unsafe { WaitForSingleObject(bell.0, u32::MAX) } == WAIT_OBJECT_0 {
                    close();
                }
            };
            let _ = std::thread::Builder::new().name("oxide-private".into()).spawn(wait);
        }

        fn with_private(dir: &Path, f: impl FnOnce(HANDLE)) -> bool {
            let Some(name) = private_name(dir) else { return false };
            // SAFETY: the name ends with a zero, and the handle is closed once.
            unsafe {
                let h = OpenEventW(EVENT_MODIFY_STATE, 0, name.as_ptr());
                if h.is_null() {
                    return false;
                }
                f(h);
                CloseHandle(h);
            }
            true
        }

        pub fn end_private(dir: &Path) {
            // SAFETY: the handle is open as long as this runs.
            with_private(dir, |h| unsafe {
                SetEvent(h);
            });
        }

        pub fn any_private(dir: &Path) -> bool {
            with_private(dir, |_| {})
        }

        pub fn let_come_forward(pid: Option<u32>) {
            if let Some(pid) = pid {
                // SAFETY: a plain call. It fails if this process isn't in front itself.
                unsafe { windows_sys::Win32::UI::WindowsAndMessaging::AllowSetForegroundWindow(pid) };
            }
        }
    }

    #[cfg(not(windows))]
    mod system {
        use super::*;

        pub struct Bell;

        impl Bell {
            pub fn new(_: &Path, _: i64) -> Option<Self> {
                None
            }

            pub fn wait(&self, _: Duration) -> bool {
                false
            }
        }

        pub fn wake(_: &Path, _: i64) -> bool {
            true
        }
        pub fn let_come_forward(_: Option<u32>) {}
        pub fn private(_: &Path, _: impl FnOnce() + Send + 'static) {}
        pub fn end_private(_: &Path) {}
        pub fn any_private(_: &Path) -> bool {
            false
        }
    }

    pub use system::{Bell, any_private, end_private, let_come_forward, private, wake};

    /// Waits for the bell, or just so long without one.
    pub fn pause(bell: Option<&Bell>, most: Duration) {
        if !bell.is_some_and(|b| b.wait(most)) {
            std::thread::sleep(most);
        }
    }
}

#[cfg(test)]
mod tests;
