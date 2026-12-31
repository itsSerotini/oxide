use std::sync::mpsc;

use super::*;
use crate::ProfileChange;
use crate::downloads::{DownloadId, Item, State};
use crate::session::{SessionGroup, SessionTab, SessionWorkspace};

struct Dir(PathBuf);

impl Dir {
    fn new(name: &str) -> Self {
        let d = std::env::temp_dir().join(format!("oxide-windows-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        Self(d)
    }

    fn open(&self) -> Profile {
        Profile::open(&self.0).unwrap()
    }

    fn start(&self) -> (Profile, Begun) {
        self.start_with(Start::User { restore: true }).unwrap()
    }

    fn start_with(&self, how: Start) -> Option<(Profile, Begun)> {
        let mut p = self.open();
        let b = p.begin(how).unwrap()?;
        Some((p, b))
    }

    /// All windows that come back, as a user's start has them.
    fn all(&self) -> Vec<(Profile, Begun)> {
        let (p, b) = self.start();
        let more = b.more.clone();
        let mut all = vec![(p, b)];
        all.extend(more.into_iter().map(|id| self.start_with(Start::Again(id)).unwrap()));
        all
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Tabs in a group, two workspaces and a split.
fn session(name: &str) -> Session {
    let tab = |n: usize, group| SessionTab {
        title: format!("{name} {n}"),
        history: vec![format!("https://{name}.test/before"), format!("https://{name}.test/{n}")],
        cursor: 1,
        group,
        muted: n == 1,
    };
    let ws = |w: &str| SessionWorkspace {
        name: format!("{name} {w}"),
        groups: vec![SessionGroup { name: format!("{name} group"), color: crate::GroupColor::Teal, collapsed: true }],
        tabs: vec![tab(0, None), tab(1, Some(0)), tab(2, Some(0))],
        active: Some(1),
        split: Some(2),
    };
    Session { essentials: vec![tab(9, None)], workspaces: vec![ws("home"), ws("work")], active_workspace: 1 }
}

fn set(p: &Profile, sql: &str) {
    p.conn.execute(sql, []).unwrap();
}

/// Moves what was noted of a window into the past.
fn earlier(p: &Profile, id: i64, by: i64) {
    set(p, &format!("UPDATE windows SET closed = closed - {by}, saved = saved - {by}, used = used - {by} WHERE id = {id}"));
}

fn sessions(all: &[(Profile, Begun)]) -> Vec<Session> {
    let mut v: Vec<Session> = all.iter().map(|(_, b)| b.browser.session()).collect();
    v.sort_by(|a, b| a.essentials[0].title.cmp(&b.essentials[0].title));
    v
}

/// Three windows with a session each: `a`, `b` and `c`.
fn three(d: &Dir) -> [Profile; 3] {
    ["a", "b", "c"].map(|name| {
        let (mut p, _) = d.start();
        p.save_session(&session(name)).unwrap();
        p
    })
}

#[test]
fn every_window_comes_back_after_a_close_and_after_a_crash() {
    for crash in [false, true] {
        let d = Dir::new(if crash { "crash" } else { "close" });
        let windows = three(&d);
        // Each writes again after the others did: nobody's tabs are overwritten.
        let ids: Vec<i64> = windows.iter().map(|p| p.me().unwrap()).collect();
        for (i, (mut p, name)) in windows.into_iter().zip(["a", "b", "c"]).enumerate() {
            let mut s = session(name);
            s.workspaces[0].tabs[0].title = format!("changed {name}");
            p.save_session(&s).unwrap();
            if i == 1 {
                p.used();
            }
            if !crash {
                p.closed();
            }
        }
        let all = d.all();
        assert_eq!(all.len(), 3, "crash: {crash}");
        let want: Vec<Session> = ["a", "b", "c"]
            .map(|n| {
                let mut s = session(n);
                s.workspaces[0].tabs[0].title = format!("changed {n}");
                s
            })
            .into();
        assert_eq!(sessions(&all), want);
        let mut now: Vec<i64> = all.iter().map(|(p, _)| p.me().unwrap()).collect();
        now.sort();
        assert_eq!(now, ids);
        // They are taken: another start has nothing of theirs, and no other takes them.
        assert!(d.start_with(Start::Again(ids[0])).is_none());
        let (_p, b) = d.start();
        assert!(b.new && b.more.is_empty() && b.browser.workspace().tabs.len() == 1);
        assert_eq!(b.browser.active_tab().unwrap().url(), "oxide://newtab");
        assert_eq!(b.browser.essentials.len(), 1, "with the pinned ones");
    }
}

#[test]
fn a_window_closed_while_others_went_on_is_done_with() {
    let d = Dir::new("alone");
    let [a, b, c] = three(&d);
    let id = a.me().unwrap();
    a.closed();
    earlier(&a, id, 2 * TOGETHER);
    drop(a);
    b.closed();
    c.closed();
    drop((b, c));
    let all = d.all();
    assert_eq!(sessions(&all), [session("b"), session("c")]);
    assert_eq!(all[0].0.conn.query_row("SELECT COUNT(*) FROM session_tabs WHERE win = ?1", [id], |r| r.get::<_, i64>(0)).unwrap(), 0);
    assert!(!lock_path(&d.0, id).exists());
}

/// One window crashes, the others go on: the next start brings it back, and only it.
#[test]
fn a_window_that_crashed_alone_comes_back() {
    let d = Dir::new("one-crash");
    let [a, b, c] = three(&d);
    drop(b);
    c.closed();
    drop(c);
    let (p, begun) = d.start();
    assert_eq!((begun.browser.session(), begun.new, begun.more.len()), (session("b"), false, 0));
    drop((a, p, begun));
}

#[test]
fn a_start_without_the_tabs_of_last_time_has_none_of_any_window() {
    let d = Dir::new("fresh");
    let windows = three(&d);
    windows[1].used();
    earlier(&windows[0], windows[0].me().unwrap(), 5);
    earlier(&windows[2], windows[2].me().unwrap(), 5);
    drop(windows);
    let (p, mut b) = d.start_with(Start::User { restore: false }).unwrap();
    assert!(b.more.is_empty() && !b.new);
    assert_eq!(b.browser.workspaces[0].name, "b home", "the names of the last one's workspaces stay");
    b.browser.forget_tabs();
    assert!(b.browser.take_load_requests().is_empty());
    let left: i64 = p.conn.query_row("SELECT COUNT(DISTINCT win) FROM session_tabs", [], |r| r.get(0)).unwrap();
    assert_eq!(left, 1, "nothing is left of the others");
}

/// Many starts at the same moment: each window comes back once.
#[test]
fn starts_at_the_same_time_share_nothing() {
    let d = Dir::new("race");
    drop(three(&d));
    let begin = std::sync::Barrier::new(6);
    let all: Vec<(Profile, Begun)> = std::thread::scope(|s| {
        let run = |_| {
            s.spawn(|| {
                let mut p = d.open();
                begin.wait();
                let b = p.begin(Start::User { restore: true }).unwrap().unwrap();
                (p, b)
            })
        };
        (0..6).map(run).collect::<Vec<_>>().into_iter().map(|t| t.join().unwrap()).collect()
    });
    let mut ids: Vec<i64> = all.iter().map(|(p, _)| p.me().unwrap()).collect();
    ids.sort();
    ids.dedup();
    assert_eq!(ids.len(), 6);
    let old: Vec<_> = all.iter().filter(|(_, b)| !b.new).map(|(_, b)| b.browser.session()).collect();
    assert_eq!(old.len(), 3);
    for n in ["a", "b", "c"] {
        assert_eq!(old.iter().filter(|s| **s == session(n)).count(), 1, "{n}");
    }
}

fn item(name: &str, state: State, path: Option<PathBuf>, finished: Option<SystemTime>) -> Item {
    Item {
        id: DownloadId(0),
        name: name.into(),
        from: "files.test".into(),
        url: "https://files.test/a".into(),
        path,
        received: 1,
        total: None,
        state,
        program: false,
        speed: 0.0,
        finished,
        asked: None,
        choose: false,
        part: None,
    }
}

#[test]
fn downloads_are_a_windows_own_until_it_is_gone() {
    let d = Dir::new("downloads");
    let [mut a, mut b, mut c] = three(&d);
    for (p, n) in [(&mut a, "a"), (&mut b, "b"), (&mut c, "c")] {
        p.save_downloads(&[item(n, State::Done, None, None), item(n, State::Running, None, None)]).unwrap();
    }
    let names = |p: &Profile| p.downloads().unwrap().into_iter().map(|i| i.name).collect::<Vec<_>>();
    assert_eq!(names(&a), ["a", "a"], "what runs in one window isn't another's");
    let id = b.me().unwrap();
    b.closed();
    earlier(&b, id, 2 * TOGETHER);
    drop(b);
    // Nobody will have its tabs again; its downloads go on in the next window's list.
    let (p, begun) = d.start();
    assert!(begun.new);
    assert_eq!((names(&p), names(&a), names(&c)), (vec!["b".to_string(); 2], vec!["a".to_string(); 2], vec!["c".to_string(); 2]));
}

#[test]
fn a_cleared_history_is_cleared_in_windows_that_do_not_run() {
    let d = Dir::new("clear");
    let [mut a, mut b, c] = three(&d);
    std::fs::create_dir_all(&d.0).unwrap();
    let (part, mine) = (d.0.join("Unfinished 1.oxide-part"), d.0.join("mine.txt"));
    std::fs::write(&part, "x").unwrap();
    std::fs::write(&mine, "x").unwrap();
    let old = SystemTime::now() - Duration::from_secs(9999);
    let failed = || State::Failed("x".into());
    b.save_downloads(&[
        item("new", failed(), Some(part.clone()), Some(SystemTime::now())),
        item("odd", failed(), Some(mine.clone()), Some(SystemTime::now())),
        item("old", State::Done, None, Some(old)),
    ])
    .unwrap();
    let id = b.me().unwrap();
    drop(b);
    c.closed();
    let closed = c.me().unwrap();
    drop(c);
    let count = |p: &Profile, table: &str, id: i64| {
        p.conn.query_row(&format!("SELECT COUNT(*) FROM {table} WHERE win = ?1"), [id], |r| r.get::<_, i64>(0)).unwrap()
    };
    a.forget_others(Some(SystemTime::now() - Duration::from_secs(60)), false).unwrap();
    assert_eq!((count(&a, "downloads", id), count(&a, "session_tabs", closed)), (1, 0));
    assert!(count(&a, "session_tabs", id) > 0, "one that crashed can still come back");
    assert!(!part.exists() && mine.exists(), "only a part of ours is deleted");
    a.forget_others(None, true).unwrap();
    assert_eq!(count(&a, "downloads", id), 0);
    let s = a.session_of(id).unwrap().unwrap();
    assert!(s.workspaces.iter().flat_map(|w| &w.tabs).chain(&s.essentials).all(|t| t.history.len() == 1 && t.cursor == 0));
    assert_eq!(s.workspaces[0].tabs[2].history, ["https://b.test/2"]);
}

/// The lists of windows that are gone go to the next one, however often it has happened.
#[test]
fn downloads_that_change_hands_twice_find_a_place() {
    let d = Dir::new("hands");
    let [mut a, mut b, mut c] = three(&d);
    b.save_downloads(&[item("b", State::Done, None, None)]).unwrap();
    c.save_downloads(&[item("c", State::Done, None, None)]).unwrap();
    a.save_downloads(&[item("a", State::Done, None, None)]).unwrap();
    let of_b = b.me().unwrap();
    drop(b);
    a.order(of_b, Order::Forget(DownloadId(1))).unwrap();
    // Neither had the time to save its list.
    drop((a, c));
    for _ in 0..3 {
        let (p, _) = d.start_with(Start::User { restore: false }).unwrap();
        let mut names: Vec<_> = p.downloads_where("win <> ?1", -1).unwrap().into_iter().map(|i| i.name).collect();
        names.sort();
        assert_eq!(names, ["a", "b", "c"]);
        set(&p, "DELETE FROM windows");
    }
}

#[test]
fn one_list_of_downloads_for_all_windows() {
    let d = Dir::new("one-list");
    let [mut a, mut b, mut c] = three(&d);
    let with = |n: u64, name: &str, state| Item { id: DownloadId(n), ..item(name, state, None, None) };
    b.save_downloads(&[with(4, "b4", State::Running), with(3, "b3", State::Done)]).unwrap();
    c.save_downloads(&[with(4, "c4", State::Done)]).unwrap();
    let seen = a.other_downloads().unwrap();
    assert_eq!(seen.iter().map(|i| i.name.as_str()).collect::<Vec<_>>(), ["b4", "b3", "c4"]);
    let (win, no) = seen[0].id.elsewhere().unwrap();
    assert_eq!((win, no, DownloadId(4).elsewhere()), (b.me().unwrap(), DownloadId(4), None));
    // A window that runs does it itself.
    assert!(a.order(win, Order::Cancel(no)).unwrap().is_empty());
    assert_eq!((b.words().unwrap(), c.words().unwrap()), (vec![Word::Download(Order::Cancel(no))], vec![]));
    let since = SystemTime::UNIX_EPOCH + Duration::from_secs(5);
    for (what, t) in [(What::Cache, None), (What::SiteData, Some(since)), (What::History, None)] {
        a.tell_cleared(what, t).unwrap();
        assert_eq!((b.words().unwrap(), c.words().unwrap()), (vec![Word::Cleared(what, t)], vec![Word::Cleared(what, t)]));
    }
    a.tell_cleared_site("example.com").unwrap();
    assert_eq!(b.words().unwrap(), [Word::ClearedSite("example.com".into())]);
    c.words().unwrap();
    for t in [Some(since), None] {
        a.forget_downloads(t).unwrap();
        assert_eq!(
            (b.words().unwrap(), c.words().unwrap()),
            (vec![Word::Download(Order::ForgetSince(t))], vec![Word::Download(Order::ForgetSince(t))])
        );
    }
    // What another had that is gone is this one's now.
    c.closed();
    let gone = c.me().unwrap();
    drop(c);
    let had = a.order(gone, Order::Forget(DownloadId(4))).unwrap();
    assert_eq!((had.len(), had[0].id.elsewhere()), (1, Some((gone, DownloadId(4)))));
    assert_eq!((a.downloads().unwrap().len(), a.other_downloads().unwrap().len()), (1, 2));
    let lost = b.me().unwrap();
    drop(b);
    a.forget_downloads(None).unwrap();
    assert!(a.downloads_where("win = ?1", lost).unwrap().is_empty());
    for (s, o) in [("cancel 1", true), ("cancel", false), ("format 1", false), ("retry -1", false), ("since 0", true)] {
        assert_eq!(Order::read(s).is_some(), o, "{s}");
    }
}

#[test]
fn a_link_goes_to_the_window_used_last() {
    let d = Dir::new("link");
    let link = Url::parse("https://example.com/a?b=c").unwrap();
    assert!(!d.open().hand_over(&link).unwrap(), "no window is open");
    let [mut a, mut b, mut c] = three(&d);
    std::thread::sleep(Duration::from_millis(5));
    b.used();
    let (tx, rx) = mpsc::channel();
    b.watch(move |news| tx.send(news).is_ok());
    let sender = std::thread::spawn({
        let (mut p, link) = (d.open(), link.clone());
        move || p.hand_over(&link).unwrap()
    });
    let since = Instant::now();
    assert_eq!(rx.recv_timeout(Duration::from_secs(10)), Ok(crate::profile::News::Words));
    if cfg!(windows) {
        assert!(since.elapsed() < Duration::from_millis(600), "it is woken: {:?}", since.elapsed());
    }
    assert_eq!(b.words().unwrap(), [Word::Open(link.clone())]);
    assert!(sender.join().unwrap());
    assert!(a.words().unwrap().is_empty() && b.words().unwrap().is_empty() && c.words().unwrap().is_empty());

    // It hangs: the link isn't lost, and doesn't come twice.
    assert!(!d.open().hand_over_within(&link, Duration::from_millis(50)).unwrap());
    assert!(b.words().unwrap().is_empty());
    // All close.
    a.close_others(Duration::ZERO);
    assert_eq!((b.words().unwrap(), c.words().unwrap()), (vec![Word::Close], vec![Word::Close]));
    assert!(a.words().unwrap().is_empty());
}

#[test]
fn only_addresses_of_the_web_come_from_outside() {
    for good in ["https://example.com/", " http://example.com/a b ", "HTTPS://EXAMPLE.com", "https://[::1]:8/x"] {
        assert!(link_from_outside(good).is_some(), "{good}");
    }
    let long = format!("https://example.com/{}", "a".repeat(MAX_LINK));
    for bad in [
        "",
        "example.com",
        "oxide://settings",
        "OXIDE://settings/data",
        "file:///C:/x",
        "javascript:alert(1)",
        "data:text/html,x",
        "blob:https://a/b",
        "--dump",
        "--renderer",
        "https://",
        "about:blank",
        "ms-settings:x",
        r"C:\Windows\x.exe",
        &long,
    ] {
        assert!(link_from_outside(bad).is_none(), "{bad}");
    }
    // Nor from the profile, whoever wrote there.
    let d = Dir::new("words");
    let (mut p, _) = d.start();
    let id = p.me().unwrap();
    for (what, url) in
        [("open", "'oxide://settings'"), ("open", "NULL"), ("open", "x'ff00'"), ("run", "'https://a.test/'"), ("open", "'https://b.test/'")]
    {
        set(&p, &format!("INSERT INTO inbox (win, what, url) VALUES ({id}, '{what}', {url})"));
    }
    assert_eq!(p.words().unwrap(), [Word::Open(Url::parse("https://b.test/").unwrap())]);
}

/// A profile of Phase 19, with two windows. What the user arranges in it from then on is there
/// at the next start.
#[test]
fn what_the_user_arranges_is_there_again() {
    let d = Dir::new("arranged");
    std::fs::create_dir_all(&d.0).unwrap();
    let c = rusqlite::Connection::open(d.0.join("browser.db")).unwrap();
    for m in &crate::profile::MIGRATIONS[..7] {
        m.apply(&c).unwrap();
    }
    c.execute_batch(
        "PRAGMA user_version = 7;
         INSERT INTO windows (id, saved, used) VALUES (1, 1, 1), (2, 2, 2);
         INSERT INTO session_workspaces VALUES (1, 0, 'One', 0, NULL), (2, 0, 'Two', 0, NULL);
         INSERT INTO session_groups VALUES (2, 0, 0, 'Docs', 0);
         INSERT INTO session_tabs VALUES (1, 0, 0, 'A', 'https://a.test/', 0, NULL, 0),
             (2, 0, 0, 'B', 'https://b.test/', 0, 0, 0), (2, 0, 1, 'C', 'https://c.test/', 0, NULL, 0);",
    )
    .unwrap();
    drop(c);
    let mut all = d.all();
    let docs = SessionGroup { name: "Docs".into(), color: crate::GroupColor::Grey, collapsed: false };
    let two = all.iter().position(|w| w.1.browser.workspaces[0].groups.len() == 1).unwrap();
    assert_eq!((all.len(), &all[two].1.browser.session().workspaces[0].groups), (2, &vec![docs]));
    let mut want = Vec::new();
    for (i, (p, w)) in all.iter_mut().enumerate() {
        let b = &mut w.browser;
        let tab = b.workspace().tabs[0].id;
        let g = b.new_group(tab).unwrap();
        b.rename_group(g, &format!("Group {i}"));
        b.group_mut(g).unwrap().color = crate::GroupColor::ALL[i + 3];
        b.toggle_group(g);
        let pin = b.open_tab("https://pin.test/");
        b.set_pinned(pin, true);
        let n = b.add_workspace().unwrap();
        b.rename_workspace(n, &format!("Added {i}"));
        b.move_workspace(n, 0);
        b.show_something(0, "https://there.test/");
        p.save_session(&b.session()).unwrap();
        want.push(b.session());
    }
    drop(all);
    let got = sessions(&d.all());
    assert_eq!(got.len(), 2);
    assert!(want.iter().all(|w| got.contains(w)), "{got:#?}");
    let g = &want[1].workspaces[1].groups;
    assert_eq!((want[1].essentials.len(), want[1].workspaces[0].name.as_str()), (1, "Added 1"));
    assert_eq!((g[g.len() - 1].name.as_str(), g[g.len() - 1].color, g[g.len() - 1].collapsed), ("Group 1", crate::GroupColor::Clay, true));
}

/// A profile of Phase 18 has one session, whose downloads are there too.
#[test]
fn an_older_profile_keeps_its_tabs_and_downloads() {
    let d = Dir::new("older");
    std::fs::create_dir_all(&d.0).unwrap();
    let c = rusqlite::Connection::open(d.0.join("browser.db")).unwrap();
    for m in &crate::profile::MIGRATIONS[..5] {
        m.apply(&c).unwrap();
    }
    c.execute_batch(
        "PRAGMA user_version = 5;
         INSERT INTO session_meta VALUES ('active_workspace', 1);
         INSERT INTO session_workspaces VALUES (0, 'Home', 0, NULL), (1, 'Work', 1, 0);
         INSERT INTO session_groups VALUES (1, 0, 'Docs', 1);
         INSERT INTO session_tabs VALUES (-1, 0, 'Pin', 'https://pin.test/', 0, NULL, 0),
             (0, 0, 'H', 'https://h.test/', 0, NULL, 0),
             (1, 0, 'W0', 'https://w.test/0', 0, 0, 1), (1, 1, 'W1', 'https://w.test/a' || char(10) || 'https://w.test/1', 1, NULL, 0);
         INSERT INTO downloads (pos, name, origin, url, received, state, who) VALUES (0, 'a.zip', 'w.test', 'https://w.test/a.zip', 7, 'done', 'user');
         INSERT INTO settings VALUES ('page.zoom', '120');",
    )
    .unwrap();
    drop(c);
    let (p, b) = d.start();
    let s = b.browser.session();
    assert_eq!((s.active_workspace, s.essentials.len(), s.workspaces.len(), b.more.len(), b.new), (1, 1, 2, 0, false));
    let w = &s.workspaces[1];
    assert_eq!((w.name.as_str(), w.active, w.split, w.groups[0].collapsed), ("Work", Some(1), Some(0), true));
    assert_eq!(w.groups[0].color, crate::GroupColor::Grey);
    assert_eq!((w.tabs[0].group, w.tabs[0].muted, w.tabs[1].history.len(), w.tabs[1].cursor), (Some(0), true, 2, 1));
    let items = p.downloads().unwrap();
    assert_eq!((items.len(), items[0].name.as_str(), items[0].received), (1, "a.zip", 7));
    assert_eq!(p.settings().unwrap().len(), 1);
}

#[test]
fn a_first_start_is_one_and_the_next_is_none() {
    let d = Dir::new("first");
    let (mut p, b) = d.start();
    assert!(!b.new && b.browser.history.is_empty() && b.browser.bookmarks.is_empty() && b.browser.essentials.is_empty());
    let urls: Vec<_> = b.browser.workspaces.iter().map(|w| w.tabs.iter().map(|t| t.url()).collect::<Vec<_>>()).collect();
    assert_eq!(urls, [["oxide://newtab"]; 3], "nothing the user didn't open");
    p.apply(&[ProfileChange::ClearHistory { since: None }]).unwrap();
    // Another window beside it is an empty one, though nothing was saved yet.
    let (_q, b) = d.start();
    assert!(b.new && b.browser.workspace().tabs.len() == 1);
}

#[test]
fn a_window_that_comes_back_has_its_place() {
    let dir = Dir::new("place");
    let at = |x| Place { x, y: 10, w: 900, h: 700, maximized: false };
    let (one, b) = dir.start();
    assert_eq!(b.place, None, "the first one ever goes where the system puts it");
    one.set_place(at(100));
    one.used();
    // Beside it: a step down and to the right, and not maximized.
    one.set_place(Place { maximized: true, ..at(100) });
    let (two, b) = dir.start_with(Start::User { restore: false }).unwrap();
    assert_eq!(b.place, Some(Place { x: 132, y: 42, maximized: false, ..at(100) }));
    two.set_place(at(-1900));
    std::thread::sleep(std::time::Duration::from_millis(5));
    two.used();
    drop((one, two));
    // Both come back, each to its own place.
    let all = dir.all();
    let mut places: Vec<Option<Place>> = all.iter().map(|w| w.1.place).collect();
    places.sort_by_key(|p| p.map(|p| p.x));
    assert_eq!(places, [Some(at(-1900)), Some(Place { maximized: true, ..at(100) })]);
    drop(all);
    // Without the tabs of last time it still opens where the last one was.
    let (_three, b) = dir.start_with(Start::User { restore: false }).unwrap();
    assert!(b.place.is_some());
}

#[test]
fn a_place_that_makes_no_sense_counts_as_none() {
    let place = Place { x: -5, y: 0, w: 200, h: 20_000, maximized: true };
    assert_eq!(Place::read(&place.text()), Some(place));
    for odd in ["", "1 2 3 4", "0 0 100 700 0", "0 0 900 700 2", "999999 0 900 700 0", "0 0 900 700 0 0", "a b c d e"] {
        assert_eq!(Place::read(odd), None, "{odd}");
    }
}

#[test]
fn tabs_go_to_another_window_only_once_it_has_them() {
    let d = Dir::new("tabs");
    let [mut a, mut b, _c] = three(&d);
    let rows = |p: &Profile| p.conn.query_row("SELECT COUNT(*) FROM windows", [], |r| r.get::<_, i64>(0)).unwrap();
    let sent = session("sent");
    let to = b.me().unwrap();
    assert_eq!(a.window_of(std::process::id()).unwrap().is_some(), true);
    assert_eq!(a.window_of(1).unwrap(), None);
    assert!(a.other_window().unwrap().is_some());

    // It hangs: nothing is left behind, and they stay here.
    assert!(!a.hand_tabs_within(to, &sent, Duration::from_millis(50)).unwrap());
    assert!(b.words().unwrap().is_empty());
    assert_eq!(rows(&a), 3);

    let taker = std::thread::spawn(move || {
        let until = Instant::now() + Duration::from_secs(10);
        loop {
            let words = b.words().unwrap();
            if !words.is_empty() || Instant::now() > until {
                return (words, b);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    });
    assert!(a.hand_tabs_within(to, &sent, Duration::from_secs(10)).unwrap());
    let (words, b) = taker.join().unwrap();
    let [Word::Tabs(got)] = &words[..] else { panic!("{words:?}") };
    assert_eq!(got.workspaces[0].tabs, sent.workspaces[0].tabs);
    assert_eq!(rows(&b), 3);

    // A new window is written down, and whoever starts it has them.
    let id = a.new_window_with(&sent, None).unwrap();
    let (_p, begun) = d.start_with(Start::Again(id)).unwrap();
    assert_eq!(begun.browser.session().workspaces[0].tabs.len(), sent.workspaces[0].tabs.len());
}
