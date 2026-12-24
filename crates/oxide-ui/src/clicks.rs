//! Which click or key is good for what: a page may save a file, open a tab or go fullscreen
//! only as the user acts in it.
//!
//! What the user does counts for the page they do it in, for the pages around that one, and
//! for frames in it of the page's own origin; not for a frame of another site beside or
//! below it, and not for the page that comes after. A load has the click that was there
//! when it began: a server can hold its answer back until the user clicks on something else.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use oxide_core::TabId;
use oxide_core::downloads::{Handoff, Hint};
use oxide_core::frames::is_frame;
use oxide_core::loader::{LoadEvent, Loader};
use oxide_core::page::PageError;

use crate::shell::Shell;

/// The last thing the user did in a page.
#[derive(Debug, Clone, Copy)]
struct Input {
    /// The page: its tab or frame, and that one's navigation.
    page: (TabId, u64),
    at: Instant,
    /// Whether a file may be saved for it.
    files: bool,
}

/// What a load began with.
#[derive(Debug, Clone, Copy)]
struct Lead {
    nav: u64,
    click: Option<Instant>,
    /// A page goes back or forth in its tab's history: that isn't the user, though the place
    /// it comes to may once have been their choice.
    back: bool,
}

#[derive(Debug, Default)]
pub struct Clicks {
    input: Option<Input>,
    /// The newest load of each tab and frame.
    leads: HashMap<TabId, Lead>,
    /// Tabs that frames opened which may not save files.
    never: HashSet<TabId>,
    used: Option<Instant>,
}

impl Clicks {
    const FRESH: Duration = Duration::from_secs(5);
    /// Those of tabs and frames that are gone are dropped when there are so many.
    const MANY: usize = 256;

    /// The user pressed a mouse button (0: left, 1: middle, 2: right) in a page.
    pub fn button(&mut self, shell: &Shell, tab: TabId, button: u16) {
        // The right one opens a menu, whose entries are the user's own choice.
        if button < 2 {
            self.input(shell, tab, button == 0);
        }
    }

    /// The user pressed a key that does something in a page. `files`: it is no shortcut.
    pub fn key(&mut self, shell: &Shell, tab: TabId, files: bool) {
        self.input(shell, tab, files);
    }

    fn input(&mut self, shell: &Shell, tab: TabId, files: bool) {
        self.input = shell.page_of(tab).map(|(nav, _)| Input { page: (tab, nav), at: Instant::now(), files });
    }

    /// What the user did so far counts no more.
    pub fn forget(&mut self) {
        self.input = None;
    }

    /// The input, if it is new and the page it was in is still there.
    fn fresh(&self, shell: &Shell) -> Option<Input> {
        let i = self.input.filter(|i| i.at.elapsed() < Self::FRESH)?;
        // So are those around it: a frame of the page before can still be there for a moment.
        let (mut at, mut nav) = i.page;
        loop {
            if shell.page_of(at).is_none_or(|(n, _)| n != nav) {
                return None;
            }
            match shell.frames.get(at) {
                Some(f) => (at, nav) = (f.parent, f.parent_nav),
                None => return Some(i),
            }
        }
    }

    /// Whether the user just did something in this very page.
    pub fn in_page(&self, shell: &Shell, tab: TabId) -> bool {
        self.fresh(shell).is_some_and(|i| i.page.0 == tab)
    }

    /// What the user just did in `tab` or a frame of it. Good for one thing.
    fn take(&mut self, shell: &Shell, tab: TabId) -> Option<Input> {
        let i = self.fresh(shell).filter(|i| shell.frames.within(i.page.0, tab))?;
        self.input = None;
        Some(i)
    }

    /// Whether the page of `tab` may do something that takes a click. It uses it up.
    pub fn spend(&mut self, shell: &Shell, tab: TabId) -> bool {
        self.take(shell, tab).is_some()
    }

    /// The page of `tab` wants a new tab. It gets one right after the user did something in
    /// it, and the same click is good for one file, here or there. Otherwise the user is
    /// told, or has said that this site may.
    pub fn open_tab(&mut self, shell: &mut Shell, (tab, nav): (TabId, u64), url: &str, no_downloads: bool) -> bool {
        let Some((_, page)) = shell.page_of(tab).filter(|(n, _)| *n == nav) else { return false };
        let Some(i) = self.take(shell, tab) else {
            let root = shell.frames.root_of(tab);
            let Some(at) = nav_of(shell, root) else { return false };
            let no_downloads = no_downloads || self.may_not_save(shell, tab);
            let news = shell.popups.block((root, at), url, page.site(), no_downloads);
            let allowed = match shell.site_of(root) {
                Some(site) => shell.settings.for_site(&site, "popups") == "allow",
                None => shell.settings.get("privacy.popups") == "allow",
            };
            if news && allowed {
                self.open_last(shell, root);
            }
            return news;
        };
        let new = shell.browser.open_tab_for(url, Some(page.site()));
        self.led(shell, new, i.files.then_some(i.at), false);
        if no_downloads || self.may_not_save(shell, tab) {
            self.forbid(shell, new);
        }
        true
    }

    /// Opens the last tab that was blocked for a page that may open some. Each address once,
    /// and not without end: the list of them stays.
    fn open_last(&mut self, shell: &mut Shell, root: TabId) {
        if let Some((url, by, no_downloads)) = shell.popups.pass(root) {
            self.open_for(shell, &url, by, no_downloads);
        }
    }

    /// Opens what was blocked: the user says so.
    pub fn open_blocked(&mut self, shell: &mut Shell, blocked: crate::popups::Blocked) {
        for (url, by, no_downloads) in blocked.urls {
            self.open_for(shell, &url, by, no_downloads);
        }
    }

    fn open_for(&mut self, shell: &mut Shell, url: &str, by: String, no_downloads: bool) {
        let new = shell.browser.open_tab_for(url, Some(by));
        self.led(shell, new, None, false);
        if no_downloads {
            self.forbid(shell, new);
        }
    }

    /// The user followed a link in the page of `from`, which `to` now loads. If the page has
    /// saved a file for that very click, it was that one's.
    pub fn followed(&mut self, shell: &Shell, from: TabId, to: TabId) {
        let at = self.fresh(shell).filter(|i| i.page.0 == from).map_or_else(Instant::now, |i| i.at);
        self.led(shell, to, Some(at), false);
        if from != to && (self.may_not_save(shell, from) || shell.page_of(from).is_some_and(|(_, p)| p.no_downloads)) {
            self.forbid(shell, to);
        }
    }

    /// The click that lets the page of `tab` save a file.
    fn for_file(&self, shell: &Shell, tab: TabId) -> Option<Instant> {
        let i = self.fresh(shell).filter(|i| i.files)?;
        let clicked = i.page.0;
        let same = || match (shell.page_of(clicked), shell.page_of(tab)) {
            (Some((_, a)), Some((_, b))) => a.principal.same(&b.principal),
            _ => false,
        };
        let counts = shell.frames.within(clicked, tab) || shell.frames.within(tab, clicked) && same();
        counts.then_some(i.at)
    }

    /// The newest load of `tab` began, for this click.
    pub fn led(&mut self, shell: &Shell, tab: TabId, click: Option<Instant>, back: bool) {
        if self.leads.len() >= Self::MANY {
            self.leads.retain(|&t, _| nav_of(shell, t).is_some());
        }
        if let Some(nav) = nav_of(shell, tab) {
            self.leads.insert(tab, Lead { nav, click, back });
        }
    }

    fn arrived(&mut self, tab: TabId, nav: u64) -> (Option<Instant>, bool) {
        if self.leads.get(&tab).is_none_or(|l| l.nav != nav) {
            return (None, false);
        }
        self.leads.remove(&tab).map_or((None, false), |l| (l.click, l.back))
    }

    /// Whether `click` allows a file. It does so once, and none before it does any more.
    fn allows(&mut self, click: Option<Instant>) -> bool {
        let ok = click.is_some() && click > self.used;
        if ok {
            self.used = click;
        }
        ok
    }

    /// Whether a page is in a tab that was opened by a frame which may not save files.
    fn may_not_save(&self, shell: &Shell, tab: TabId) -> bool {
        self.never.contains(&shell.frames.root_of(tab))
    }

    /// A tab that a frame opened which may not save files: nor may the tab.
    fn forbid(&mut self, shell: &Shell, tab: TabId) {
        self.never.retain(|&t| nav_of(shell, t).is_some());
        self.never.insert(tab);
    }

    /// First look at an event: files are saved or asked about, frames update their own
    /// tree, messages between windows are delivered. The others come back.
    pub fn arrive(&mut self, ev: LoadEvent, shell: &mut Shell, loader: &mut Loader) -> Option<LoadEvent> {
        // A load that turned out to be a file: it is saved, and the tab or frame goes on
        // with what it had.
        if let LoadEvent::Done { tab, nav, result } = &ev {
            let led = self.arrived(*tab, *nav);
            if let Err(PageError::File(file)) = result {
                self.save_file(shell, loader, (*tab, *nav), file, led);
            } else if !led.1 && shell.browser.tab_any(*tab).is_some_and(|t| t.nav == *nav && t.place(t.cursor).asked_by.is_none()) {
                // The user themselves took the tab elsewhere.
                self.never.remove(tab);
            }
        }
        // A frame's page that goes elsewhere: with a click it got itself.
        let lead = match &ev {
            LoadEvent::Navigate { tab, .. } if is_frame(*tab) => Some((*tab, nav_of(shell, *tab), self.for_file(shell, *tab))),
            _ => None,
        };
        let ev = {
            let browser = &shell.browser;
            let page_of = |t: TabId| match browser.tab_any(t).map(|t| (t.nav, &t.load)) {
                Some((nav, oxide_core::LoadState::Loaded(p))) => Some((nav, p.clone())),
                _ => None,
            };
            shell.frames.dispatch(ev, loader, &page_of)
        };
        if let Some((tab, before, click)) = lead
            && nav_of(shell, tab) != before
        {
            self.led(shell, tab, click, false);
        }
        self.note_frames(shell);
        match ev? {
            LoadEvent::Download { tab, nav, url, name } => {
                if let Some((_, page)) = shell.page_of(tab).filter(|(n, _)| *n == nav && !self.may_not_save(shell, tab)) {
                    let clicked = self.allows(self.for_file(shell, tab));
                    let hint = Hint { name, origin: page.principal.url().clone() };
                    loader.downloads().get(url, Some(hint), &page.asker, is_frame(tab), clicked);
                }
                None
            }
            LoadEvent::SaveData { tab, nav, name, mime, data } => {
                if let Some((_, page)) = shell.page_of(tab).filter(|(n, _)| *n == nav && !self.may_not_save(shell, tab)) {
                    let clicked = self.allows(self.for_file(shell, tab));
                    loader.downloads().save(data, &name, &mime, &page.site(), &page.url, clicked);
                }
                None
            }
            ev => Some(ev),
        }
    }

    /// Hands an event to the tabs. True if anything changed.
    pub fn apply(&mut self, ev: LoadEvent, shell: &mut Shell, loader: &mut Loader) -> bool {
        // What a page starts is noted with the click it is for, once it has a number. An event
        // of a page that is gone starts nothing, and must not change what is under way.
        let lead = match &ev {
            LoadEvent::Navigate { tab, .. } => Some((*tab, nav_of(shell, *tab), self.for_file(shell, *tab), false)),
            LoadEvent::History { tab, change, .. } if change.is_go() => Some((*tab, nav_of(shell, *tab), self.for_file(shell, *tab), true)),
            _ => None,
        };
        // A tab's page arrived or changed: its iframes follow.
        let synced = match &ev {
            LoadEvent::Done { tab, .. } | LoadEvent::Updated { tab, .. } => Some(*tab),
            _ => None,
        };
        let file = if let LoadEvent::Done { tab, result: Err(PageError::File(_)), .. } = &ev { Some(*tab) } else { None };
        let changed = shell.browser.apply_load_event(ev);
        if let Some((tab, before, click, back)) = lead
            && nav_of(shell, tab) != before
        {
            self.led(shell, tab, click, back);
        }
        if let Some(t) = file.and_then(|t| shell.browser.tab_any(t)) {
            let (tab, y) = (t.id, t.place(t.cursor).scroll);
            shell.come_back_to(tab, y);
        }
        if let Some(tab) = synced
            && let Some(t) = shell.browser.tab_any(tab)
            && let oxide_core::LoadState::Loaded(page) = &t.load
        {
            let (nav, page) = (t.nav, page.clone());
            shell.frames.sync(tab, nav, &page, loader);
            self.note_frames(shell);
        }
        changed
    }

    /// Frames that a page put in, or pointed elsewhere: that page asks for what is loaded.
    fn note_frames(&mut self, shell: &mut Shell) {
        for (frame, by) in shell.frames.take_started() {
            let click = self.for_file(shell, by);
            self.led(shell, frame, click, false);
        }
    }

    /// Saves what a tab or frame loaded, a file.
    fn save_file(
        &mut self,
        shell: &Shell,
        loader: &Loader,
        (tab, nav): (TabId, u64),
        file: &Handoff,
        (click, back): (Option<Instant>, bool),
    ) {
        let by = match shell.frames.get(tab) {
            Some(f) if f.nav == nav && f.may_download() && !self.may_not_save(shell, tab) => Some(f.around.site.clone()),
            Some(_) => {
                // Its connection must not wait for the frame to go.
                file.refuse();
                return;
            }
            None => {
                let Some(t) = shell.browser.tab_any(tab).filter(|t| t.nav == nav) else { return };
                let by = t.place(t.cursor).asked_by;
                // The user may have chosen this place once, but it was a page that came back to it.
                let by =
                    by.or_else(|| back.then(|| oxide_net::Url::parse(t.url()).map_or(String::new(), |u| oxide_net::cookies::site_of(&u))));
                if by.is_some() && self.may_not_save(shell, tab) {
                    file.refuse();
                    return;
                }
                by
            }
        };
        let clicked = by.is_none() || self.allows(click);
        loader.downloads().offer(file, by.as_deref(), clicked);
    }
}

/// The number of a tab's or frame's newest load.
fn nav_of(shell: &Shell, tab: TabId) -> Option<u64> {
    if is_frame(tab) { shell.frames.get(tab).map(|f| f.nav) } else { shell.browser.tab_any(tab).map(|t| t.nav) }
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::sync::{Arc, mpsc};

    use oxide_core::Browser;
    use oxide_core::downloads::State;
    use oxide_core::script::HostMsg;
    use oxide_html::{Document, NodeId};

    use super::*;
    use crate::tokens::ThemeMode;

    /// Two sites: the outer page is on `127.0.0.1`, `OTHER` in it stands for `localhost`,
    /// `OWN` for the page's own. `/file` is a file; `/late` one whose headers wait.
    struct Bench {
        shell: Shell,
        loader: Loader,
        clicks: Clicks,
        tab: TabId,
        release: mpsc::Sender<()>,
        dir: std::path::PathBuf,
    }

    impl Bench {
        fn new(name: &str, outer: &'static str, inner: &'static str) -> Self {
            let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let port = server.local_addr().unwrap().port();
            let (release, held) = mpsc::channel::<()>();
            let held = Arc::new(std::sync::Mutex::new(held));
            std::thread::spawn(move || {
                for mut c in server.incoming().flatten() {
                    let held = held.clone();
                    std::thread::spawn(move || {
                        let (mut head, mut buf) = (Vec::new(), [0; 1024]);
                        while !head.windows(4).any(|w| w == b"\r\n\r\n") {
                            match c.read(&mut buf) {
                                Ok(n) if n > 0 => head.extend_from_slice(&buf[..n]),
                                _ => return,
                            }
                        }
                        let head = String::from_utf8_lossy(&head).into_owned();
                        let (extra, body) = match head.split(' ').nth(1).unwrap_or_default() {
                            "/" => ("", outer),
                            "/inner" => ("", inner),
                            path => {
                                if path == "/late" {
                                    let _ = held.lock().unwrap().recv();
                                }
                                ("Content-Disposition: attachment\r\n", "x")
                            }
                        };
                        let body =
                            body.replace("OTHER", &format!("http://localhost:{port}")).replace("OWN", &format!("http://127.0.0.1:{port}"));
                        let n = body.len();
                        let _ = write!(
                            c,
                            "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nCache-Control: no-store\r\nContent-Length: {n}\r\nConnection: close\r\n{extra}\r\n{body}"
                        );
                    });
                }
            });
            let dir = std::env::temp_dir().join(format!("oxide-clicks-{name}-{}", std::process::id()));
            let mut loader = Loader::new(oxide_net::HttpsMode::Permissive, Arc::new(|| {})).unwrap();
            loader.save_downloads_in(dir.clone());
            let mut shell = Shell::with_browser(ThemeMode::Dark, Browser::with_demo_session());
            shell.browser.take_load_requests();
            let tab = shell.browser.open_tab(&format!("http://127.0.0.1:{port}/"));
            shell.browser.activate(tab);
            let mut b = Self { shell, loader, clicks: Clicks::default(), tab, release, dir };
            let frames = outer.matches("<iframe").count();
            b.until(|b| {
                b.shell.page_of(b.tab).is_some_and(|(_, p)| p.title.as_deref() == Some("ready"))
                    && b.shell.frames.all().filter(|f| f.page().is_some()).count() == frames
            });
            b
        }

        /// As the window does it.
        fn turn(&mut self) {
            for r in self.shell.browser.take_load_requests() {
                self.loader.start_with(r.tab, r.nav, r.url, r.post, r.asked_by, Default::default());
            }
            for ev in self.loader.drain() {
                if let Some(ev) = self.clicks.arrive(ev, &mut self.shell, &mut self.loader) {
                    self.clicks.apply(ev, &mut self.shell, &mut self.loader);
                }
            }
            std::thread::sleep(Duration::from_millis(5));
        }

        fn until(&mut self, done: impl Fn(&Self) -> bool) {
            let end = Instant::now() + Duration::from_secs(20);
            while !done(self) {
                assert!(Instant::now() < end, "timed out");
                self.turn();
            }
        }

        fn frame(&self) -> TabId {
            self.shell.frames.all().next().expect("a frame").id
        }

        fn by_id(&self, tab: TabId, id: &str) -> NodeId {
            let doc = self.shell.page_of(tab).unwrap().1.document.clone();
            doc.descendants(Document::ROOT).find(|&n| doc.element(n).is_some_and(|e| e.id.as_deref() == Some(id))).unwrap()
        }

        /// The user clicks on an element of a page.
        fn click(&mut self, tab: TabId, id: &str) {
            let n = self.by_id(tab, id);
            self.clicks.button(&self.shell, tab, 0);
            assert!(self.loader.send(tab, HostMsg::Click(n)));
        }

        /// A script of a page clicks on one, without the user.
        fn by_script(&mut self, tab: TabId, id: &str) {
            let n = self.by_id(tab, id);
            assert!(self.loader.send(tab, HostMsg::Click(n)));
        }

        /// Whether the only file was saved at once; otherwise it waits for an answer.
        fn saved(&mut self) -> bool {
            self.until(|b| !b.loader.downloads().items().is_empty());
            let items = self.loader.downloads().items();
            assert_eq!(items.len(), 1);
            items[0].state != State::Asking
        }
    }

    impl Drop for Bench {
        fn drop(&mut self) {
            self.loader.downloads().cancel_all();
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    const OTHER: &str = "<title>ready</title><p id=text>x</p><iframe src='OTHER/inner'></iframe>";
    const OWN: &str = "<title>ready</title><p id=text>x</p><iframe src='OWN/inner'></iframe>";
    const LINKS: &str = "<a id=go href=/file>go</a><a id=late href=/late>late</a><a id=save href=/file download>save</a>
        <a id=data href=# onclick=\"const a = document.createElement('a'); a.href = window.URL.createObjectURL(new Blob(['x'])); a.download = 'x.txt'; a.click(); return false\">data</a>";

    #[test]
    fn a_click_beside_a_frame_of_another_site_is_not_its_own() {
        for (i, how) in ["go", "save", "data"].into_iter().enumerate() {
            let mut b = Bench::new(&format!("beside{i}"), OTHER, LINKS);
            b.click(b.tab, "text");
            b.by_script(b.frame(), how);
            assert!(!b.saved(), "{how}");
        }
    }

    #[test]
    fn a_click_in_a_frame_is_good_for_it() {
        for (i, how) in ["go", "save", "data"].into_iter().enumerate() {
            let mut b = Bench::new(&format!("inside{i}"), OTHER, LINKS);
            b.click(b.frame(), how);
            assert!(b.saved(), "{how}");
        }
    }

    #[test]
    fn a_click_counts_for_frames_of_the_same_origin() {
        for (i, how) in ["go", "save"].into_iter().enumerate() {
            let mut b = Bench::new(&format!("same{i}"), OWN, LINKS);
            b.click(b.tab, "text");
            b.by_script(b.frame(), how);
            assert!(b.saved(), "{how}");
        }
    }

    /// The server answers when the user has clicked on something: too late.
    #[test]
    fn held_back_headers_catch_no_click() {
        // Even one in the frame itself.
        for (i, inside) in [false, true].into_iter().enumerate() {
            let mut b = Bench::new(&format!("late{i}"), OTHER, LINKS);
            let frame = b.frame();
            let nav = b.shell.frames.get(frame).unwrap().nav;
            // The page is what it was while the frame loads.
            b.by_script(frame, "late");
            b.until(|b| b.shell.frames.get(frame).unwrap().nav != nav);
            b.clicks.button(&b.shell, if inside { frame } else { b.tab }, 0);
            b.release.send(()).unwrap();
            assert!(!b.saved());
        }
        // As it loads with the page around it.
        let mut b = Bench::new("first", "<title>ready</title><p id=text>x</p>", LINKS);
        let tab = b.tab;
        b.loader.eval(tab, "const f = document.createElement('iframe'); f.src = '/late'; document.body.append(f)");
        b.until(|b| b.shell.frames.all().count() == 1);
        b.clicks.button(&b.shell, tab, 0);
        b.release.send(()).unwrap();
        assert!(!b.saved());
    }

    /// The page that was clicked asks for what it loads in a frame of another site. A click
    /// has to wait for a slow server, too.
    #[test]
    fn a_page_leads_its_frame_to_a_file() {
        const OUTER: &str = "<title>ready</title><a id=lead href=# onclick=\"document.querySelector('iframe').src = 'OTHER/late'; return false\">x</a><iframe src='OTHER/inner'></iframe>";
        let mut b = Bench::new("lead", OUTER, LINKS);
        let nav = b.shell.frames.get(b.frame()).unwrap().nav;
        b.click(b.tab, "lead");
        b.until(|b| b.shell.frames.get(b.frame()).unwrap().nav != nav);
        b.release.send(()).unwrap();
        assert!(b.saved());
    }

    /// Links with the name of a frame open in the page itself (named targets are not
    /// supported): the click is that page's all the same.
    #[test]
    fn a_link_with_the_name_of_a_frame() {
        const OUTER: &str = "<title>ready</title><a id=to href=/file target=f>x</a><iframe name=f src='OTHER/inner'></iframe>";
        let mut b = Bench::new("named", OUTER, LINKS);
        b.click(b.tab, "to");
        assert!(b.saved());
    }

    #[test]
    fn a_click_belongs_to_one_page_and_is_good_for_one_file() {
        let mut b = Bench::new("one", OTHER, LINKS);
        let (tab, frame) = (b.tab, b.frame());
        b.clicks.button(&b.shell, frame, 0);
        let click = b.clicks.for_file(&b.shell, frame);
        assert!(click.is_some());
        assert_eq!(b.clicks.for_file(&b.shell, tab), click, "the page around it");
        assert!(b.clicks.allows(click) && !b.clicks.allows(click));
        assert!(b.clicks.allows(Some(Instant::now())));
        assert!(!b.clicks.allows(click), "one before that");
        b.clicks.button(&b.shell, tab, 0);
        assert!(b.clicks.for_file(&b.shell, tab).is_some() && b.clicks.for_file(&b.shell, frame).is_none());
        // Others than the left button save nothing; the middle one opens tabs.
        b.clicks.forget();
        b.clicks.button(&b.shell, tab, 2);
        assert!(b.clicks.take(&b.shell, tab).is_none());
        b.clicks.button(&b.shell, tab, 1);
        assert!(b.clicks.for_file(&b.shell, tab).is_none() && b.clicks.spend(&b.shell, tab));
        assert!(b.clicks.take(&b.shell, tab).is_none(), "once");
        // The page that comes next hasn't been clicked.
        b.clicks.button(&b.shell, tab, 0);
        let nav = nav_of(&b.shell, tab);
        b.shell.browser.reload(tab);
        b.until(|b| nav_of(&b.shell, tab) != nav && b.shell.page_of(tab).is_some());
        assert!(b.clicks.for_file(&b.shell, tab).is_none() && b.clicks.take(&b.shell, tab).is_none());
        // Old answers don't take what a newer load began with, nor do wishes of a page that
        // is gone change it.
        b.clicks.led(&b.shell, tab, Some(Instant::now()), true);
        let now = nav_of(&b.shell, tab).unwrap();
        let old = LoadEvent::Navigate { tab, nav: now - 1, url: "/file".into(), post: None, replace: false, sandbox: None };
        b.clicks.apply(old, &mut b.shell, &mut b.loader);
        assert_eq!(b.clicks.arrived(tab, now - 1), (None, false));
        assert!(b.clicks.arrived(tab, now).1);
        assert_eq!(b.clicks.arrived(tab, now), (None, false));
    }

    /// Whatever a tab was opened with is all it has.
    #[test]
    fn a_new_tab_has_the_click_it_was_opened_with() {
        for (button, saved) in [(0, true), (1, false)] {
            let mut b = Bench::new(&format!("tab{button}"), OTHER, LINKS);
            let url = b.shell.page_of(b.tab).unwrap().1.url.join("/file").unwrap();
            let at = (b.tab, nav_of(&b.shell, b.tab).unwrap());
            let tabs = |b: &Bench| b.shell.browser.workspace().tabs.len();
            let n = tabs(&b);
            assert!(b.clicks.open_tab(&mut b.shell, at, url.as_str(), false), "nobody clicked: the user is told");
            assert_eq!((tabs(&b), b.shell.popups.of(b.tab).unwrap().urls.len()), (n, 1));
            b.clicks.button(&b.shell, b.tab, button);
            assert!(!b.clicks.open_tab(&mut b.shell, (at.0, at.1 + 1), url.as_str(), false), "another page's wish");
            assert!(b.clicks.open_tab(&mut b.shell, at, url.as_str(), false), "which didn't use it up");
            assert!(!b.clicks.open_tab(&mut b.shell, at, url.as_str(), false), "once");
            assert_eq!(b.saved(), saved);
        }
        // A site that may open tabs opens each once, and those save no files by themselves.
        let mut b = Bench::new("allowed", OTHER, LINKS);
        let site = b.shell.site_of(b.tab).unwrap();
        b.shell.settings.set_site(&site, "popups", Some("allow"));
        let at = (b.tab, nav_of(&b.shell, b.tab).unwrap());
        let n = b.shell.browser.workspace().tabs.len();
        for i in 0..100 {
            b.clicks.open_tab(&mut b.shell, at, &format!("https://x.test/{}", i / 2), false);
        }
        assert_eq!(b.shell.browser.workspace().tabs.len(), n + 20, "but not without end");
        assert!(b.shell.popups.of(b.tab).is_none());
        // A link followed with a click that the page has saved a file for.
        let mut b = Bench::new("both", OTHER, LINKS);
        let tab = b.tab;
        b.clicks.button(&b.shell, tab, 0);
        let click = b.clicks.for_file(&b.shell, tab);
        assert!(b.clicks.allows(click));
        b.clicks.followed(&b.shell, tab, tab);
        let nav = nav_of(&b.shell, tab).unwrap();
        let (led, _) = b.clicks.arrived(tab, nav);
        assert!(led.is_some() && !b.clicks.allows(led));
    }
}
