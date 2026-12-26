//! What the history page shows: every visit in the profile, by day, looked for on a thread of
//! its own, as there can be very many.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, Sender, channel};

use rusqlite::Connection;

use crate::HistoryEntry;
use crate::loader::Waker;

/// A page the user was at on a day.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Visited {
    pub url: String,
    pub title: String,
    /// The day, as `2026-12-22`, and the time of the last visit on it, as `18:04`. Both as the
    /// clock here says.
    pub day: String,
    pub time: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Wanted {
    pub words: String,
    /// At most so many.
    pub most: usize,
    /// Told apart by this.
    pub no: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Found {
    pub no: u64,
    pub visits: Vec<Visited>,
    /// There are more.
    pub more: bool,
    /// The days that are today and yesterday.
    pub today: String,
    pub yesterday: String,
}

/// Newest first, each address once a day. `stop` is asked now and then whether that is still
/// of use.
pub fn find(conn: &Connection, wanted: &Wanted, stop: impl Fn() -> bool) -> rusqlite::Result<Option<Found>> {
    let words: Vec<String> = wanted.words.split_whitespace().map(str::to_lowercase).collect();
    let day = |of: &str| conn.query_row(&format!("SELECT date('now', 'localtime'{of})"), [], |r| r.get::<_, String>(0));
    let mut out = Found { no: wanted.no, today: day("")?, yesterday: day(", '-1 day'")?, ..Default::default() };
    let mut stmt = conn.prepare(
        "SELECT v.url, h.title, date(v.at / 1000, 'unixepoch', 'localtime'), strftime('%H:%M', v.at / 1000, 'unixepoch', 'localtime')
         FROM visits v JOIN history h ON h.url = v.url ORDER BY v.at DESC, v.id DESC",
    )?;
    let mut rows = stmt.query([])?;
    let (mut seen, mut today): (HashSet<String>, String) = Default::default();
    let mut n = 0u32;
    while let Some(r) = rows.next()? {
        n += 1;
        if n.is_multiple_of(512) && stop() {
            return Ok(None);
        }
        // (What is damaged is left out.)
        let (Ok(url), Ok(title), Ok(Some(day)), Ok(Some(time))) = (r.get::<_, String>(0), r.get::<_, String>(1), r.get(2), r.get(3)) else {
            continue;
        };
        if !words.is_empty() {
            let text = format!("{}\n{}\n{url}", title, crate::shown_url(&url)).to_lowercase();
            if !words.iter().all(|w| text.contains(w)) {
                continue;
            }
        }
        if day != today {
            seen.clear();
            today.clone_from(&day);
        }
        if !seen.insert(url.clone()) {
            continue;
        }
        if out.visits.len() >= wanted.most {
            out.more = true;
            break;
        }
        // (In one line: a page may have put breaks in its title.)
        let title = title.split(|c: char| c.is_whitespace() || c.is_control()).filter(|w| !w.is_empty()).collect::<Vec<_>>().join(" ");
        out.visits.push(Visited { url, title, day, time });
    }
    Ok(Some(out))
}

/// The same without a profile: of what is in memory, where only the last visit is known.
pub fn in_memory(history: &[HistoryEntry], wanted: &Wanted) -> Found {
    let look = || -> rusqlite::Result<Option<Found>> {
        let mut conn = Connection::open_in_memory()?;
        let tx = conn.transaction()?;
        tx.execute_batch(
            "CREATE TABLE history (url TEXT PRIMARY KEY, title TEXT NOT NULL);
             CREATE TABLE visits (id INTEGER PRIMARY KEY, url TEXT NOT NULL, at INTEGER NOT NULL);",
        )?;
        for h in history.iter().rev() {
            tx.execute("INSERT OR IGNORE INTO history (url, title) VALUES (?1, ?2)", [&h.url, &h.title])?;
            tx.execute("INSERT INTO visits (url, at) VALUES (?1, ?2)", rusqlite::params![h.url, h.last])?;
        }
        tx.commit()?;
        find(&conn, wanted, || false)
    };
    look().ok().flatten().unwrap_or(Found { no: wanted.no, ..Default::default() })
}

/// Looks for what the page wants, off the window's thread.
#[derive(Debug)]
pub struct Finder {
    to: Sender<Wanted>,
    from: Receiver<Found>,
}

impl Finder {
    /// `None` if the profile is only in memory.
    pub fn new(dir: &std::path::Path, wake: Waker) -> Option<Self> {
        if dir.as_os_str().is_empty() {
            return None;
        }
        let path: PathBuf = dir.join("browser.db");
        let (to, wants) = channel::<Wanted>();
        let (answer, from) = channel();
        let run = move || {
            let conn = Connection::open_with_flags(&path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).ok();
            let mut next = None;
            while let Some(mut wanted) = next.take().or_else(|| wants.recv().ok()) {
                // Only the last one is of interest.
                while let Ok(newer) = wants.try_recv() {
                    wanted = newer;
                }
                let waiting = std::cell::RefCell::new(None);
                let stop = || {
                    let mut w = waiting.borrow_mut();
                    if w.is_none() {
                        *w = wants.try_recv().ok();
                    }
                    w.is_some()
                };
                let found = conn.as_ref().map(|c| find(c, &wanted, stop));
                next = waiting.take();
                match found {
                    Some(Ok(None)) => continue,
                    Some(Ok(Some(f))) => {
                        if answer.send(f).is_err() {
                            return;
                        }
                    }
                    _ => {
                        if answer.send(Found { no: wanted.no, ..Default::default() }).is_err() {
                            return;
                        }
                    }
                }
                wake();
            }
        };
        std::thread::Builder::new().name("oxide-history".into()).spawn(run).ok()?;
        Some(Self { to, from })
    }

    pub fn ask(&self, wanted: Wanted) {
        let _ = self.to.send(wanted);
    }

    /// The newest answer, if one came.
    pub fn answer(&self) -> Option<Found> {
        self.from.try_iter().last()
    }
}

/// A day as people say it: "Today", or "Tuesday, 22 December 2026".
pub fn day_name(day: &str, found: &Found) -> String {
    if day == found.today {
        return "Today".into();
    }
    if day == found.yesterday {
        return "Yesterday".into();
    }
    let mut parts = day.split('-').map(|p| p.parse::<i64>().unwrap_or(0));
    let (y, m, d) = (parts.next().unwrap_or(0), parts.next().unwrap_or(0), parts.next().unwrap_or(0));
    const MONTHS: [&str; 12] =
        ["January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December"];
    const DAYS: [&str; 7] = ["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"];
    let Some(month) = usize::try_from(m - 1).ok().and_then(|m| MONTHS.get(m)) else { return day.into() };
    // Sakamoto's way to the day of the week.
    let year = if m < 3 { y - 1 } else { y };
    let shift = [0, 3, 2, 5, 0, 3, 5, 1, 4, 6, 2, 4][(m - 1) as usize];
    let of_week = (year + year / 4 - year / 100 + year / 400 + shift + d).rem_euclid(7) as usize;
    format!("{}, {d} {month} {y}", DAYS[of_week])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn days_have_names() {
        let f = Found { today: "2026-12-26".into(), yesterday: "2026-12-25".into(), ..Default::default() };
        let names = ["2026-12-26", "2026-12-25", "2026-12-22", "2024-02-29", "nonsense"].map(|d| day_name(d, &f));
        assert_eq!(names, ["Today", "Yesterday", "Tuesday, 22 December 2026", "Thursday, 29 February 2024", "nonsense"]);
    }
}
