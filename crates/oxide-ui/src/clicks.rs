//! Which click or key is good for what: a page may save a file, open a tab or go fullscreen
//! only as the user acts in it.
//!
//! What the user does counts for the page they do it in, for the pages around that one, and
//! for frames in it of the page's own origin; not for a frame of another site beside or
//! below it, and not for the page that comes after. A load has the click that was there
//! when it began: a server can hold its answer back until the user clicks on something else.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;
use std::time::{Duration, Instant};

use oxide_core::downloads::{Handoff, Hint};
use oxide_core::frames::is_frame;
use oxide_core::loader::{LoadEvent, Loader};
use oxide_core::page::{Page, PageError};
use oxide_core::script::{MessageTarget, WindowAsk};
use oxide_core::{PostBody, TabId};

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
    /// The clicks that frames' steps in a tab's history were for, and up to when none counts
    /// any more.
    stepped: VecDeque<Instant>,
    stepped_until: Option<Instant>,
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
    #[cfg(test)]
    fn open_tab(&mut self, shell: &mut Shell, at: (TabId, u64), url: &str, no_downloads: bool) -> bool {
        self.new_tab(shell, at, url, None, no_downloads).map_or_else(|news| news, |_| true)
    }

    /// (`Err`: there is none; and whether something changed.)
    fn new_tab(
        &mut self,
        shell: &mut Shell,
        (tab, nav): (TabId, u64),
        url: &str,
        post: Option<PostBody>,
        no_downloads: bool,
    ) -> Result<TabId, bool> {
        let Some((_, page)) = shell.page_of(tab).filter(|(n, _)| *n == nav && shell.frames.may_open_tabs(tab)) else { return Err(false) };
        // (A click in a page counts no more once another is in front of it.)
        let click = if shell.on_screen(tab, nav) { self.take(shell, tab) } else { None };
        let Some(i) = click else {
            let root = shell.frames.root_of(tab);
            let Some(at) = nav_of(shell, root) else { return Err(false) };
            // (There is nothing to open later without what a form sends, nor in an empty tab.)
            if post.is_some() || url == "about:blank" {
                return Err(false);
            }
            let no_downloads = no_downloads || self.may_not_save(shell, tab);
            let news = shell.popups.block((root, at), url, page.site(), no_downloads);
            let allowed = match shell.site_of(root) {
                Some(site) => shell.settings.for_site(&site, "popups") == "allow",
                None => shell.settings.get("privacy.popups") == "allow",
            };
            if news && allowed {
                self.open_last(shell, root);
            }
            return Err(news);
        };
        let new = shell.browser.open_tab_with(url, post, Some(page.site()));
        self.led(shell, new, i.files.then_some(i.at), false);
        if no_downloads || self.may_not_save(shell, tab) {
            self.forbid(shell, new);
        }
        Ok(new)
    }

    /// Does what a page wants with other windows. Other events come back.
    pub fn windows(&mut self, ev: LoadEvent, shell: &mut Shell, loader: &mut Loader, changed: &mut bool) -> Option<LoadEvent> {
        if let LoadEvent::External { tab, nav, url } = &ev {
            *changed |= crate::questions::page_link(shell, self, (*tab, *nav), url);
            return None;
        }
        let (LoadEvent::OpenTab { tab, nav, .. } | LoadEvent::TellWindow { tab, nav, .. }) = &ev else { return Some(ev) };
        let from = (*tab, *nav);
        let (_, page) = shell.page_of(from.0).filter(|(n, _)| *n == from.1)?;
        match ev {
            LoadEvent::OpenTab { url, target, window, post, no_downloads, .. } => {
                if !target.is_empty() {
                    let found = shell.frames.named(from.0, &target, &|t| page_in(shell, t));
                    // (Where the user has gone to a page of Oxide since, it isn't theirs any more.)
                    let found = found.filter(|f| !is_ours(shell, f.0));
                    if let Some((to, act)) = found {
                        // (Without an address the page only wants to have the window.)
                        if !url.is_empty() {
                            *changed |= self.lead_to(shell, loader, (from, &page), (to, act), &url, post);
                        }
                        if is_frame(to) {
                            oxide_core::frames::tell_page(loader, from, window);
                        }
                        if !is_frame(to) && shell.frames.root_of(from.0) != to {
                            if window != 0 {
                                shell.frames.link(from, &page, window, &target, to, loader);
                            }
                            if shell.browser.tab(to).is_some() && shell.on_screen(from.0, from.1) && self.spend(shell, from.0) {
                                shell.browser.activate(to);
                                *changed = true;
                            }
                        }
                        return None;
                    }
                    // It may not lead the page around it.
                    if ["_self", "_parent", "_top"].iter().any(|t| target.eq_ignore_ascii_case(t)) {
                        return None;
                    }
                }
                let url = if url.is_empty() { "about:blank" } else { &url };
                match self.new_tab(shell, from, url, post, no_downloads) {
                    Ok(new) => {
                        *changed = true;
                        if window != 0 {
                            shell.frames.link(from, &page, window, &target, new, loader);
                        }
                    }
                    Err(news) => {
                        *changed |= news;
                        oxide_core::frames::tell_page(loader, from, window);
                    }
                }
            }
            LoadEvent::TellWindow { target, ask, .. } => {
                let to = shell.frames.window(from, target).filter(|&t| !is_ours(shell, t))?;
                let own = matches!(target, MessageTarget::Own);
                match ask {
                    // The user's own tabs stay.
                    WindowAsk::Close if matches!(target, MessageTarget::Window(_)) || own && loader.was_opened(to) => {
                        shell.browser.close_tab_any(to);
                        // Its name is free at once.
                        let browser = &shell.browser;
                        shell.frames.retain_windows(|t| browser.tab_any(t).is_some(), loader);
                        *changed = true;
                    }
                    WindowAsk::Focus
                        if !is_frame(to)
                            && shell.browser.tab(to).is_some()
                            && shell.on_screen(from.0, from.1)
                            && self.spend(shell, from.0) =>
                    {
                        shell.browser.activate(to);
                        *changed = true;
                    }
                    WindowAsk::Go(url) => {
                        let act = match target {
                            MessageTarget::Window(_) => Some(false),
                            // Only among pages of one origin: the page the user came from
                            // doesn't change behind their back.
                            MessageTarget::Opener => {
                                shell.page_of(to).is_some_and(|(_, p)| p.principal.same(&page.principal)).then_some(false)
                            }
                            _ => shell.frames.may_lead(from.0, to, &|t| page_in(shell, t)),
                        };
                        *changed |= self.lead_to(shell, loader, (from, &page), (to, act?), &url, None);
                    }
                    _ => {}
                }
            }
            _ => {}
        }
        None
    }

    /// The page of `from` shows something in `to`, another tab or frame. `act`: it may if the
    /// user just did something in it.
    fn lead_to(
        &mut self,
        shell: &mut Shell,
        loader: &mut Loader,
        (from, page): ((TabId, u64), &Page),
        (to, act): (TabId, bool),
        url: &str,
        post: Option<PostBody>,
    ) -> bool {
        let click = self.for_file(shell, from.0);
        if act && !self.spend(shell, from.0) {
            return false;
        }
        if is_frame(to) {
            let Ok(url) = oxide_net::Url::parse(url) else { return false };
            shell.frames.navigate_by(to, url, post, (from.0, page), loader);
            self.note_frames(shell);
        } else {
            shell.browser.navigate_with(to, url, post, Some(page.site()));
            if page.no_downloads || self.may_not_save(shell, from.0) {
                self.forbid(shell, to);
            }
        }
        self.led(shell, to, click, false);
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

    /// Whether a frame's step for a click is one of its tab: once for each click, whichever
    /// frame it is, or many frames together could fill the list.
    fn may_step(&mut self, click: Option<Instant>) -> bool {
        let Some(at) = click.filter(|at| Some(*at) > self.stepped_until && !self.stepped.contains(at)) else { return false };
        self.stepped.push_back(at);
        if self.stepped.len() > 32 {
            self.stepped_until = self.stepped_until.max(self.stepped.pop_front());
        }
        true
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
        let mut led = None;
        if let LoadEvent::Done { tab, nav, result } = &ev {
            let led = *led.insert(self.arrived(*tab, *nav));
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
            let page_of = |t: TabId| page_of_tab(browser, t);
            shell.frames.dispatch(ev, loader, &page_of)
        };
        if let Some((tab, before, click)) = lead
            && nav_of(shell, tab) != before
        {
            self.led(shell, tab, click, false);
        }
        self.note_frames(shell);
        for (root, change) in shell.frames.take_changes() {
            use oxide_core::frames::{FrameChange as F, FrameStep};
            let counts = match &change {
                // Only what the user did in it: a frame could keep them from going back.
                // One step for each thing they did, or it could fill the list.
                F::Step(FrameStep { frame, .. }) => {
                    let click = led.map_or_else(|| self.for_file(shell, *frame), |l| l.0);
                    self.may_step(click)
                }
                F::Go { frame, .. } => match (shell.page_of(root), shell.page_of(*frame)) {
                    (Some((_, a)), Some((_, b))) => a.principal.same(&b.principal) && shell.frames.may_leave(*frame),
                    _ => false,
                },
                _ => true,
            };
            shell.browser.frame_changed(root, change, counts);
        }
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

/// The page of a tab.
/// Whether a tab has a page of Oxide itself.
fn is_ours(shell: &Shell, tab: TabId) -> bool {
    shell.browser.tab_any(tab).is_some_and(oxide_core::Tab::is_internal)
}

fn page_in(shell: &Shell, tab: TabId) -> Option<(u64, Arc<Page>)> {
    page_of_tab(&shell.browser, tab)
}

fn page_of_tab(browser: &oxide_core::Browser, tab: TabId) -> Option<(u64, Arc<Page>)> {
    match browser.tab_any(tab).map(|t| (t.nav, &t.load)) {
        Some((nav, oxide_core::LoadState::Loaded(p))) => Some((nav, p.clone())),
        _ => None,
    }
}

/// The number of a tab's or frame's newest load.
fn nav_of(shell: &Shell, tab: TabId) -> Option<u64> {
    if is_frame(tab) { shell.frames.get(tab).map(|f| f.nav) } else { shell.browser.tab_any(tab).map(|t| t.nav) }
}

#[cfg(test)]
pub(crate) mod tests {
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
    pub(crate) struct Bench {
        pub shell: Shell,
        pub loader: Loader,
        pub clicks: Clicks,
        pub tab: TabId,
        release: mpsc::Sender<()>,
        pub dir: std::path::PathBuf,
        /// Who has the passwords.
        pub hub: Option<crate::passwords::hub::Hub>,
        /// What pages wrote to the clipboard.
        written: Vec<String>,
        /// The page of the tab is laid out with this.
        pub text: Option<oxide_gfx::TextSystem>,
    }

    impl Bench {
        pub(crate) fn new(name: &str, outer: &'static str, inner: &'static str) -> Self {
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
                            path if path.starts_with("/page") => ("", "<title>page</title>"),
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
            let mut b = Self { shell, loader, clicks: Clicks::default(), tab, release, dir, hub: None, written: Vec::new(), text: None };
            let frames = outer.matches("<iframe").count();
            b.until(|b| {
                b.shell.page_of(b.tab).is_some_and(|(_, p)| p.title.as_deref() == Some("ready"))
                    && b.shell.frames.all().filter(|f| f.page().is_some()).count() == frames
            });
            b
        }

        /// As the window does it.
        pub(crate) fn turn(&mut self) {
            self.shell.follow_history(&mut self.loader);
            for r in self.shell.browser.take_load_requests() {
                if r.asked_by.is_none() {
                    self.shell.frames.unlink(r.tab, &mut self.loader);
                }
                self.loader.start_with(r.tab, r.nav, r.url, r.post, r.asked_by, Default::default());
                self.loader.with_state(r.tab, r.nav, r.state);
            }
            for ev in self.loader.drain() {
                if let LoadEvent::Navigate { tab, nav, post, .. } = &ev {
                    self.passwords();
                    let sent = self.loader.host(*tab).filter(|h| h.nav() == *nav).map(|h| h.sent());
                    self.shell.passwords.leaves(*tab, *nav, post.is_some(), sent);
                }
                let ev = self.clicks.arrive(ev, &mut self.shell, &mut self.loader);
                if let Some(LoadEvent::Site { tab, nav, ask }) = ev {
                    let done = crate::questions::ask(&mut self.shell, &mut self.clicks, (tab, nav), ask);
                    self.site_done(done);
                    continue;
                }
                if let Some(ev) = ev.and_then(|ev| self.clicks.windows(ev, &mut self.shell, &mut self.loader, &mut false)) {
                    self.clicks.apply(ev, &mut self.shell, &mut self.loader);
                }
            }
            self.passwords();
            // (After that, as in the window: what is new there is seen the next time.)
            if let (Some(text), Some((nav, page))) = (&mut self.text, self.shell.page_of(self.tab)) {
                crate::webview::layout_for(&mut self.shell.layouts, None, self.tab, nav, &page, 800.0, 600.0, text, 0.0);
            }
            std::thread::sleep(Duration::from_millis(5));
        }

        fn passwords(&mut self) {
            let Some(hub) = &mut self.hub else { return };
            let loader = &self.loader;
            let sent = |t: TabId, nav: u64| loader.host(t).filter(|h| h.nav() == nav).map(|h| h.sent());
            let target = self.clicks.input.map(|i| i.page.0).or(Some(self.tab));
            crate::passwords::look(&mut self.shell, &self.clicks, target, &sent);
            hub.work(&mut self.shell);
            hub.hear(&mut self.shell, &|(t, nav), msg| {
                if let Some(h) = loader.host(t).filter(|h| h.nav() == nav) {
                    h.send(msg);
                }
            });
        }

        /// The user does something with the list or the question.
        pub(crate) fn password(&mut self, a: crate::passwords::PasswordAction) {
            let loader = &self.loader;
            self.hub.as_mut().unwrap().act(&mut self.shell, a, 0, &|(t, nav), msg| {
                if let Some(h) = loader.host(t).filter(|h| h.nav() == nav) {
                    h.send(msg);
                }
            });
        }

        fn site_done(&mut self, done: crate::questions::Done) {
            use crate::questions::{Done, message};
            use oxide_core::script::{NoticeEvent, SiteSaid};
            let (to, said) = match done {
                Done::Say(to, said) => (to, said),
                Done::Read(to, id) => (to, SiteSaid::Clip(id, Some("copied".into()))),
                Done::Write(to, id, text) => {
                    self.written.push(text);
                    (to, SiteSaid::Wrote(id, true))
                }
                Done::Notify(to, id, ..) => (to, SiteSaid::Notice(id, NoticeEvent::Show)),
                _ => return,
            };
            self.loader.send(to.0, message(said));
        }

        #[track_caller]
        pub(crate) fn until(&mut self, done: impl Fn(&Self) -> bool) {
            let end = Instant::now() + Duration::from_secs(20);
            while !done(self) {
                assert!(Instant::now() < end, "timed out");
                self.turn();
            }
        }

        pub(crate) fn frame(&self) -> TabId {
            self.shell.frames.all().next().expect("a frame").id
        }

        pub(crate) fn by_id(&self, tab: TabId, id: &str) -> NodeId {
            let doc = self.shell.page_of(tab).unwrap().1.document.clone();
            doc.descendants(Document::ROOT).find(|&n| doc.element(n).is_some_and(|e| e.id.as_deref() == Some(id))).unwrap()
        }

        /// The user clicks on an element of a page.
        pub(crate) fn click(&mut self, tab: TabId, id: &str) {
            let n = self.by_id(tab, id);
            self.clicks.button(&self.shell, tab, 0);
            assert!(self.loader.send(tab, HostMsg::Click(n)));
        }

        /// A script of a page clicks on one, without the user.
        pub(crate) fn by_script(&mut self, tab: TabId, id: &str) {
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
            self.loader.downloads().close_all();
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    const ASKS: &str = "<title>ready</title><p id=text>x</p>
        <a id=notify onclick=\"Notification.requestPermission().then((p) => { document.title = 'n ' + p })\">x</a>
        <a id=read onclick=\"navigator.clipboard.readText().then((t) => { document.title = 'r ' + t }, (e) => { document.title = 'r ' + e.name })\">x</a>
        <a id=write onclick=\"navigator.clipboard.writeText('mine').then(() => { document.title = 'written' }, (e) => { document.title = 'w ' + e.name })\">x</a>
        <iframe name=f src='OTHER/inner'></iframe><iframe name=g src='OWN/inner'></iframe>";

    const INNER_ASKS: &str = "<title>in</title>
        <a id=notify onclick=\"Notification.requestPermission().then((p) => { document.title = 'n ' + p })\">x</a>
        <a id=read onclick=\"navigator.clipboard.readText().then((t) => { document.title = 'r ' + t }, (e) => { document.title = 'r ' + e.name })\">x</a>";

    /// The user is asked for the site they are on, once, after a click; and what they say
    /// counts from then on.
    #[test]
    fn a_page_may_do_more_once_the_user_has_said_so() {
        use crate::questions::{QuestionAction, Said, answer};
        use oxide_core::script::Power;
        let mut b = Bench::new("asks", ASKS, INNER_ASKS);
        let tab = b.tab;
        let nav = b.shell.page_of(tab).unwrap().0;
        let asked = |b: &Bench| {
            b.shell.questions.of(tab, nav).map(|q| match q.what {
                crate::questions::What::Power { power, .. } => (power, q.site.clone()),
                _ => unreachable!("only powers are asked about here"),
            })
        };
        // By itself a page gets nobody asked, whatever its scripts say of clicks.
        b.by_script(tab, "notify");
        b.until(|b| b.title(tab) == "n default");
        b.run(tab, "document.title = 'x'");
        b.by_script(tab, "read");
        b.until(|b| b.title(tab) == "r NotAllowedError");
        assert_eq!(asked(&b), None);
        b.click(tab, "notify");
        b.until(|b| asked(b) == Some((Power::Notifications, "127.0.0.1".into())));
        let q = b.shell.questions.number(tab, nav).unwrap();
        let done = answer(&mut b.shell, QuestionAction(q, Said::Allow));
        let policy = oxide_net::Policy { notifications: oxide_net::Permit::Allow, ..Default::default() };
        b.loader.set_policy(oxide_net::Policy { https: oxide_net::HttpsMode::Permissive, ..policy });
        b.site_done(done);
        b.until(|b| b.title(tab) == "n granted");
        assert_eq!(b.shell.settings.of_site("127.0.0.1", "notifications"), Some("allow"));
        b.run(tab, "new Notification('hello').onshow = () => { document.title = 'shown ' + Notification.permission }");
        b.until(|b| b.title(tab) == "shown granted");
        // Closing the question is no answer, and it doesn't come back on this page.
        b.click(tab, "read");
        b.until(|b| asked(b) == Some((Power::Clipboard, "127.0.0.1".into())));
        let q = b.shell.questions.number(tab, nav).unwrap();
        let done = answer(&mut b.shell, QuestionAction(q, Said::Nothing));
        b.run(tab, "document.title = 'x'");
        b.site_done(done);
        b.until(|b| b.title(tab) == "r NotAllowedError");
        assert_eq!(b.shell.settings.of_site("127.0.0.1", "clipboard"), None);
        b.run(tab, "document.title = 'x'");
        b.click(tab, "read");
        b.until(|b| b.title(tab) == "r NotAllowedError");
        // Once allowed it still takes a click.
        b.shell.settings.set_site("127.0.0.1", "clipboard", Some("allow"));
        b.click(tab, "read");
        b.until(|b| b.title(tab) == "r copied");
        b.clicks.forget();
        b.run(tab, "document.title = 'x'");
        b.by_script(tab, "read");
        b.until(|b| b.title(tab) == "r NotAllowedError");
        // Refused for good.
        b.shell.settings.set_site("127.0.0.1", "clipboard", Some("block"));
        b.run(tab, "document.title = 'x'");
        b.click(tab, "read");
        b.until(|b| b.title(tab) == "r NotAllowedError");
    }

    #[test]
    fn a_link_for_another_program_is_asked_about_every_time() {
        use crate::questions::{Done, QuestionAction, Said, What, answer};
        const OUTER: &str = "<title>ready</title><a id=mail href='mailto:a@b.com'>mail</a><iframe name=f src='OTHER/inner'></iframe>";
        let mut b = Bench::new("mail", OUTER, "<title>in</title><a id=mail href='mailto:x@y.com'>mail</a>");
        let (tab, f) = (b.tab, b.frame_named("f"));
        let nav = b.shell.page_of(tab).unwrap().0;
        let link = |b: &Bench| {
            let q = b.shell.questions.of(tab, nav)?;
            let What::Link { url, program } = &q.what else { return None };
            Some((b.shell.questions.number(tab, nav)?, url.clone(), program.is_some()))
        };
        // A script alone gets nobody asked, and neither does a frame of another site.
        b.by_script(tab, "mail");
        b.settle();
        b.click(f, "mail");
        b.settle();
        assert_eq!(link(&b), None);
        assert_eq!(b.title(tab), "ready", "the page stays");
        for said in [Said::Nothing, Said::Allow] {
            b.click(tab, "mail");
            b.until(|b| link(b).is_some());
            let (number, url, there_is_one) = link(&b).unwrap();
            assert_eq!(url, "mailto:a@b.com");
            let done = answer(&mut b.shell, QuestionAction(number, said));
            let open = said == Said::Allow && there_is_one;
            assert_eq!(done, if open { Done::Open(url) } else { Done::Nothing });
        }
        // A frame of the page's own origin may, but not one of another site by any way.
        b.shell.questions.retain(|_, _| false);
        b.shell.apply(crate::shell::Action::Navigate { tab: f, url: "mailto:x@y.com".into(), new_tab: true }, std::time::Instant::now());
        assert_eq!(link(&b), None);
        // A second one while the question is open changes nothing.
        b.click(tab, "mail");
        b.until(|b| link(b).is_some());
        let first = link(&b);
        b.click(tab, "mail");
        b.settle();
        assert_eq!(link(&b), first);
        b.shell.questions.retain(|_, _| false);
        // Given where Oxide was started from, to a window with no tab.
        let all: Vec<_> = b.shell.browser.workspace().tabs.iter().map(|t| t.id).collect();
        let mut none = crate::shell::Shell::with_browser(
            b.shell.system_theme,
            oxide_core::Browser::from_session(Default::default(), Vec::new(), Default::default()),
        );
        assert!(!all.is_empty());
        none.open_typed("mailto:a@b.com");
        let t = none.browser.active_tab().map(|t| (t.id, t.nav)).unwrap();
        assert!(none.questions.of(t.0, t.1).is_some());
        // What the user types needs no click in a page.
        b.shell.apply(crate::shell::Action::Go { url: "tel:123".into(), new_tab: false }, std::time::Instant::now());
        assert_eq!(link(&b).map(|l| l.1).as_deref(), Some("tel:123"));
        assert_eq!(b.title(tab), "ready");
    }

    #[test]
    fn frames_of_other_sites_have_nobody_asked() {
        let mut b = Bench::new("asks-frames", ASKS, INNER_ASKS);
        let (tab, f, g) = (b.tab, b.frame_named("f"), b.frame_named("g"));
        let nav = b.shell.page_of(tab).unwrap().0;
        b.click(f, "read");
        b.until(|b| b.title(f) == "r NotAllowedError");
        b.click(f, "notify");
        b.until(|b| b.title(f) == "n denied");
        assert!(b.shell.questions.of(tab, nav).is_none());
        b.shell.settings.set_site("localhost", "clipboard", Some("allow"));
        b.run(f, "document.title = 'x'");
        b.click(f, "read");
        b.settle();
        assert_eq!(b.title(f), "r NotAllowedError", "whatever is allowed to that site itself");
        // One of the page's own origin is the page.
        b.click(g, "notify");
        b.until(|b| b.shell.questions.of(tab, nav).is_some());
        // The question goes with the page.
        b.shell.questions.retain(|t, _| t != g);
        assert!(b.shell.questions.of(tab, nav).is_none());
    }

    #[test]
    fn writing_to_the_clipboard_takes_a_click() {
        let mut b = Bench::new("writes", ASKS, INNER_ASKS);
        let tab = b.tab;
        b.by_script(tab, "write");
        b.until(|b| b.title(tab) == "w NotAllowedError");
        assert!(b.written.is_empty());
        b.click(tab, "write");
        b.until(|b| b.title(tab) == "written");
        assert_eq!(b.written, ["mine"]);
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

    /// A link in a frame is a step for Back, of whichever site the frame is, and what a page
    /// put into `history.state` is there again after a reload.
    #[test]
    fn a_click_is_good_for_one_step() {
        let mut c = Clicks::default();
        let first = Instant::now();
        let at = |n: u64| Some(first + Duration::from_secs(n));
        assert!(!c.may_step(None) && c.may_step(at(2)) && !c.may_step(at(2)));
        assert!(c.may_step(at(1)), "one that took longer to load");
        assert!((3..60).all(|n| c.may_step(at(n))));
        assert!((1..60).all(|n| !c.may_step(at(n))) && c.stepped.len() <= 32);
    }

    #[test]
    fn frames_go_back_and_forth_with_the_tab() {
        const IN: &str = "<title>in</title><a id=go href=/page?1>x</a><a id=here href=#here>y</a>";
        for (name, outer) in [("other", OTHER), ("own", OWN)] {
            let mut b = Bench::new(&format!("steps-{name}"), outer, IN);
            let (tab, f) = (b.tab, b.frame());
            let steps = |b: &Bench| b.shell.browser.tab(tab).map(|t| (t.cursor, t.history.len())).unwrap();
            let start = steps(&b);
            // By a script alone: no step.
            b.by_script(f, "here");
            b.settle();
            assert_eq!(steps(&b), start);
            b.click(f, "go");
            b.until(|b| b.url(f) == "/page?1" && steps(b).0 == 1);
            b.shell.browser.go_back(tab);
            b.until(|b| b.url(f) == "/inner");
            assert_eq!(b.shell.page_of(f).unwrap().1.url.fragment(), Some("here"), "where it was");
            b.shell.browser.go_forward(tab);
            b.until(|b| b.url(f) == "/page?1");
            assert_eq!((steps(&b), b.title(tab)), ((1, 2), "ready".into()));
            // The page around it stays the same through all that, and takes a step of its own.
            b.run(tab, "history.pushState({ n: 41 }, '')");
            b.until(|b| steps(b) == (2, 3));
            b.shell.browser.reload(tab);
            b.until(|b| b.shell.frames.all().any(|g| g.id != f && g.page().is_some()));
            assert_eq!(steps(&b), (1, 2), "the frame is another now");
            b.run(tab, "document.title = 'n' + (history.state.n + 1)");
            b.until(|b| b.title(tab) == "n42");
        }
    }

    /// What a link shows in a frame comes with the click on the link.
    #[test]
    fn a_link_with_the_name_of_a_frame() {
        const OUTER: &str = "<title>ready</title><a id=to href=/file target=f>x</a><iframe name=f src='OTHER/inner'></iframe>";
        let mut b = Bench::new("named", OUTER, LINKS);
        b.click(b.tab, "to");
        assert!(b.saved());
    }

    const WINDOWS: &str =
        "<title>ready</title><p id=text>x</p><iframe name=f src='OTHER/inner'></iframe><iframe name=g src='OWN/inner'></iframe>
        <script>onmessage = (e) => { document.title = [e.data, e.origin.split(':')[1], e.source === window.w].join() }</script>";
    const INNER: &str = "<title>in</title><a id=self href=/page?1 target=_self>x</a><a id=top href=/page?2 target=_top>x</a><a id=beside href=/page?3 target=g>x</a>
        <a id=named href=/page?4 target=shop>x</a><p id=text>x</p>";

    impl Bench {
        fn tabs(&self) -> usize {
            self.shell.browser.workspace().tabs.len()
        }

        fn run(&mut self, tab: TabId, src: &str) {
            self.loader.eval(tab, src);
        }

        /// Lets what was asked for arrive: a page answers a later message only after it.
        fn settle(&mut self) {
            for _ in 0..60 {
                self.turn();
            }
        }

        fn title(&self, tab: TabId) -> String {
            self.shell.page_of(tab).and_then(|(_, p)| p.title.clone()).unwrap_or_default()
        }

        fn url(&self, tab: TabId) -> String {
            self.shell
                .page_of(tab)
                .map(|(_, p)| match p.url.query() {
                    Some(q) => format!("{}?{q}", p.url.path()),
                    None => p.url.path().to_string(),
                })
                .unwrap_or_default()
        }

        fn frame_named(&self, name: &str) -> TabId {
            let doc = self.shell.page_of(self.tab).unwrap().1.document.clone();
            let is = |f: &&oxide_core::frames::Frame| doc.element(f.node).is_some_and(|e| e.attr("name") == Some(name));
            self.shell.frames.all().find(is).unwrap().id
        }
    }

    #[test]
    fn names_reach_frames() {
        let mut b = Bench::new("names", WINDOWS, INNER);
        let (tab, f, g) = (b.tab, b.frame_named("f"), b.frame_named("g"));
        let n = b.tabs();
        // The page around it leads it anywhere, by link, by script and with a form.
        b.run(tab, "open('/page?a', 'f')");
        b.until(|b| b.url(f) == "/page?a");
        b.run(tab, "document.body.insertAdjacentHTML('beforeend', '<iframe name=new></iframe><form method=post action=/page?b target=new><input name=q></form>'); document.forms[0].submit()");
        b.until(|b| b.shell.frames.all().any(|f| b.url(f.id) == "/page?b"));
        // One of another site leads neither the one beside it nor, by itself, the tab.
        b.run(tab, "open('OTHER/inner'.replace('OTHER', document.querySelector('iframe').src.split('/inner')[0]), 'f')");
        b.until(|b| b.url(f) == "/inner");
        let before = b.url(g);
        b.by_script(f, "beside");
        b.by_script(f, "top");
        b.settle();
        assert_eq!((b.url(g), b.url(tab), b.tabs()), (before, "/".to_string(), n));
        assert_eq!(b.shell.popups.of(tab).map(|p| p.urls.len()), Some(1), "it wanted a tab, for all the user knows");
        // With a click it does lead the tab.
        b.click(f, "top");
        b.until(|b| b.url(tab) == "/page?2");
        assert_eq!(b.tabs(), n);
    }

    #[test]
    fn a_sandboxed_frame_opens_and_leads_nothing() {
        const OUTER: &str = "<title>ready</title><iframe name=f sandbox='allow-scripts' src='OWN/inner'></iframe>";
        let mut b = Bench::new("sandboxed", OUTER, INNER);
        let (tab, f, n) = (b.tab, b.frame(), b.tabs());
        b.click(f, "top");
        b.click(f, "named");
        b.settle();
        assert_eq!((b.url(tab), b.tabs()), ("/".to_string(), n));
    }

    /// Even beside others of its own site.
    #[test]
    fn a_sandboxed_frame_leads_only_itself() {
        const OUTER: &str = "<title>ready</title><iframe name=f sandbox='allow-scripts allow-same-origin' src='OTHER/inner'></iframe>
            <iframe name=g src='OTHER/page?g'></iframe>";
        let mut b = Bench::new("leads", OUTER, INNER);
        let (f, g) = (b.frame_named("f"), b.frame_named("g"));
        b.until(|b| b.url(g) == "/page?g");
        b.click(f, "beside");
        b.settle();
        assert_eq!(b.url(g), "/page?g");
        b.click(f, "self");
        b.until(|b| b.url(f) == "/page?1");
    }

    #[test]
    fn a_window_and_its_opener() {
        let mut b = Bench::new("opener", WINDOWS, INNER);
        let (tab, n) = (b.tab, b.tabs());
        let active = |b: &Bench| b.shell.browser.workspace().active.unwrap();
        // Not without a click. (The page can't tell itself that there was one.)
        b.run(tab, "document.dispatchEvent(new MouseEvent('click')); window.w = open('/page', 'shop'); document.title = String(w)");
        b.until(|b| b.title(tab) == "null");
        assert_eq!(b.tabs(), n);
        let _ = b.shell.popups.take(tab);
        b.click(tab, "text");
        b.run(tab, "window.w = open('', 'shop'); w.location = document.querySelector('iframe').src");
        b.until(|b| b.tabs() == n + 1 && b.url(active(b)) == "/inner");
        let shop = active(&b);
        assert_ne!(shop, tab);
        // Messages go both ways, with where they are from, and only to whom they are for.
        b.run(shop, "opener.postMessage('no', 'https://else.test'); opener.postMessage('hello', '*')");
        b.until(|b| b.title(tab) == "hello,//localhost,true");
        b.run(shop, "onmessage = (e) => { document.title = [e.data, e.source === opener, name].join() }");
        b.settle();
        b.run(tab, "w.postMessage('back', '*')");
        b.until(|b| b.title(shop) == "back,true,shop");
        // It leads its opener nowhere: that is another site's.
        b.run(shop, "opener.location = '/page?z'");
        // The page finds the tab again by its name; a frame of another site doesn't.
        b.run(tab, "open('/page?again', 'shop')");
        b.until(|b| b.url(shop) == "/page?again");
        assert_eq!(b.url(tab), "/");
        b.by_script(b.frame_named("f"), "named");
        b.settle();
        assert_eq!((b.url(shop), b.tabs()), ("/page?again".to_string(), n + 1));
        // Closed from there; and tabs of the user's own don't close themselves.
        b.run(tab, "close(); w.close()");
        b.until(|b| b.tabs() == n);
        assert!(b.shell.browser.tab_any(tab).is_some() && b.shell.browser.tab_any(shop).is_none());
        let browser = &b.shell.browser;
        b.shell.frames.retain_windows(|t| browser.tab_any(t).is_some(), &mut b.loader);
        b.run(tab, "document.title = String(w.closed)");
        b.until(|b| ["true", "false"].contains(&&*b.title(tab)));
        assert_eq!(b.title(tab), "true");
    }

    /// Where the user goes by themselves, the page that opened the tab has no part.
    #[test]
    fn the_user_ends_what_a_page_has_with_a_tab() {
        let mut b = Bench::new("cut", WINDOWS, INNER);
        let tab = b.tab;
        b.click(tab, "text");
        b.run(tab, "window.w = open('/page?1')");
        b.until(|b| b.url(b.shell.browser.workspace().active.unwrap()) == "/page?1");
        let new = b.shell.browser.workspace().active.unwrap();
        let to = b.shell.page_of(new).unwrap().1.url.join("/page?mine").unwrap();
        b.shell.browser.navigate(new, to.as_str());
        b.until(|b| b.url(new) == "/page?mine");
        b.run(tab, "w.location = '/page?theirs'; w.close()");
        b.run(new, "document.title = String(opener); close()");
        b.until(|b| b.title(new) == "null");
        b.settle();
        assert_eq!(b.url(new), "/page?mine");
    }

    /// So it is when they take the page away that opened one; and a click in a page is no
    /// good for it any more behind another.
    #[test]
    fn a_page_behind_another_opens_nothing() {
        let mut b = Bench::new("behind", WINDOWS, INNER);
        let (tab, n) = (b.tab, b.tabs());
        b.click(tab, "text");
        b.run(tab, "window.w = open('/page?1', 'shop')");
        b.until(|b| b.tabs() == n + 1 && b.url(b.shell.browser.workspace().active.unwrap()) == "/page?1");
        let new = b.shell.browser.workspace().active.unwrap();
        // The click was in the page before this one was in front.
        b.clicks.button(&b.shell, tab, 0);
        b.run(tab, "open('/page?2'); w.focus()");
        b.until(|b| b.shell.popups.of(tab).is_some());
        assert_eq!((b.tabs(), b.shell.browser.workspace().active), (n + 1, Some(new)));
        let to = b.shell.page_of(tab).unwrap().1.url.join("/page?mine").unwrap();
        b.shell.browser.navigate(tab, to.as_str());
        b.until(|b| b.url(tab) == "/page?mine");
        b.run(new, "document.title = String(opener.closed); opener.location = '/page?theirs'");
        b.until(|b| b.title(new) == "true");
        b.settle();
        assert_eq!(b.url(tab), "/page?mine");
    }

    /// A name without an address: the window as it is.
    #[test]
    fn a_window_is_found_without_leading_it() {
        let mut b = Bench::new("found", WINDOWS, INNER);
        let (tab, n) = (b.tab, b.tabs());
        b.click(tab, "text");
        b.run(tab, "open('/page?1', '_new')");
        b.until(|b| b.tabs() == n + 1 && b.url(b.shell.browser.workspace().active.unwrap()) == "/page?1");
        let new = b.shell.browser.workspace().active.unwrap();
        b.shell.browser.activate(tab);
        // Another page of that origin, which has no hold on it yet.
        b.run(tab, "location.href = '/page?next'");
        b.until(|b| b.url(tab) == "/page?next");
        b.clicks.button(&b.shell, tab, 0);
        b.run(tab, "document.dispatchEvent(new MouseEvent('click')); open('', '_new')");
        b.until(|b| b.shell.browser.workspace().active == Some(new));
        b.settle();
        assert_eq!((b.url(new), b.tabs()), ("/page?1".to_string(), n + 1));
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
