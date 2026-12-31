//! Files the user saves.
//!
//! The browser process gets and writes them; renderers have no files and only ask, through
//! [`crate::script`]. What a page starts without the user having just clicked in it waits
//! for an answer ([`State::Asking`]), and only so many of those wait at once.
//!
//! - **While it comes** a file has a name of ours (`.oxide-part`), so that nothing takes it
//!   for what it isn't yet. Only when all of it is there does it get its own name, which is
//!   never one that is taken ([`names`]).
//! - **What was cut short** can go on later, also after a restart, if the server can tell
//!   whether it still has the same file ([`oxide_net::resume`]). Its part stays until then,
//!   or until its entry goes. One the user cancels is deleted at once.
//! - **It is marked** as from the internet before its first byte is written, so Windows and
//!   other programs are careful with it.
//! - **Opening** is the user's own act. For programs it takes a second one.

pub mod names;
mod whole;

pub use whole::Whole;

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime};

use oxide_net::resume::Partial;
use oxide_net::{Destination, Download, NetClient, Request};
use parking_lot::Mutex;
use url::Url;

use crate::loader::Waker;

/// Downloads that run at the same time; more wait their turn.
const AT_A_TIME: usize = 6;
/// Files of one site that may wait for an answer, and of all sites.
const ASKING_PER_SITE: usize = 3;
const ASKING: usize = 10;
/// The most a page's own data (`blob:`, `data:`) may be, all files that wait together.
const ASKING_BYTES: usize = 64 << 20;
/// Entries kept in the list; the oldest finished ones go first.
const KEPT: usize = 200;
/// How much is gathered before it is written.
const WRITE: usize = 512 << 10;
/// How often what came is made to last: after a crash or a power cut it goes on from there.
const SAFE_EVERY: Duration = Duration::from_secs(5);
/// Why a file isn't whole that was on its way as the window closed.
const CLOSED: &str = "Oxide was closed before it was finished";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct DownloadId(pub u64);

impl DownloadId {
    /// One in the list of another window: `no` is its number there.
    pub(crate) fn of(win: i64, no: i64) -> Self {
        DownloadId(1 << 63 | (win as u64 & 0x7fff_ffff) << 32 | (no as u64 & 0xffff_ffff))
    }

    /// The window that has it, and its number there, if it is another's.
    pub fn elsewhere(self) -> Option<(i64, DownloadId)> {
        (self.0 >> 63 == 1).then_some(((self.0 >> 32 & 0x7fff_ffff) as i64, DownloadId(self.0 & 0xffff_ffff)))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum State {
    /// A page wants to save it, and the user hasn't said yes.
    Asking,
    Running,
    Done,
    Cancelled,
    Failed(String),
}

/// A download as the list shows it.
#[derive(Debug, Clone, PartialEq)]
pub struct Item {
    pub id: DownloadId,
    /// Its name in the folder; while it runs, the one it will probably get.
    pub name: String,
    /// Where it came from, for people: a host, or the page that made it.
    pub from: String,
    pub url: String,
    pub path: Option<PathBuf>,
    pub received: u64,
    pub total: Option<u64>,
    pub state: State,
    /// Opening it runs it.
    pub program: bool,
    /// Bytes per second lately.
    pub speed: f64,
    pub finished: Option<SystemTime>,
    /// Who asked for it, to ask the same way again. `None`: it isn't known.
    pub asked: Option<Asked>,
    /// It waits for the user to say where it goes ([`Downloads::allow_as`]).
    pub choose: bool,
    /// What is there of it, in the unfinished file at `path`, if it can go on from there.
    pub part: Option<Partial>,
}

/// Whose request a download was: it decides which cookies go with it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Asked {
    /// The site that did; `None` if it was the user.
    pub by: Option<String>,
    /// The origin of the page around it, for one from a frame.
    pub top: Option<String>,
}

impl Item {
    pub fn is_active(&self) -> bool {
        self.state == State::Running
    }

    /// Whether it can be had again from where it came.
    pub fn can_retry(&self) -> bool {
        matches!(self.state, State::Failed(_) | State::Cancelled) && self.url.starts_with("http")
    }
}

/// Opens a file with what Windows has for its type. A program is only opened if `sure`.
pub fn open_file(path: &Path, sure: bool) -> bool {
    // By the name it really has.
    let program = path.file_name().is_none_or(|n| names::is_program(&n.to_string_lossy()));
    if program && !sure {
        return false;
    }
    if std::env::var_os("OXIDE_CAPTURE").is_some() {
        tracing::info!(path = %path.display(), "captured window: not opening file");
        return true;
    }
    system::open(path);
    true
}

/// Shows a file in its folder.
pub fn reveal_file(path: &Path) {
    if std::env::var_os("OXIDE_CAPTURE").is_some() {
        tracing::info!(path = %path.display(), "captured window: not revealing file");
        return;
    }
    system::reveal(path);
}

/// What is to be saved.
enum What {
    /// A response that turned out to be a file.
    Open(Box<Download>),
    /// An address to get.
    Get(Box<Request>),
    /// Something the page made itself.
    Data(Vec<u8>),
    /// A page as it is, with what it shows.
    Page(Box<Whole>),
}

struct Entry {
    item: Item,
    /// Until it starts.
    what: Option<What>,
    /// To get it again. Not for forms: they would be sent twice.
    again: Option<Box<Request>>,
    /// The name it was proposed, before the server had a say.
    hint: Option<Hint>,
    /// The page that wants it.
    by: String,
    /// The file the user wants it to be.
    to: Option<PathBuf>,
    /// In place of one that is there: the user was asked.
    over: bool,
    /// The user wants to say where it goes, once its server has said what it is.
    save_as: bool,
    cancel: Arc<Cancel>,
}

impl Entry {
    fn new(item: Item, what: Option<What>, again: Option<Box<Request>>, by: String) -> Self {
        Self { item, what, again, hint: None, by, to: None, over: false, save_as: false, cancel: Arc::default() }
    }

    /// Deletes what is there of a file that won't go on.
    fn drop_part(&mut self) {
        if self.item.part.take().is_some()
            && let Some(p) = self.item.path.take().filter(|p| is_part(p))
        {
            let _ = std::fs::remove_file(p);
        }
    }
}

/// A name from a page. It counts for files of the page's own origin.
#[derive(Debug, Clone)]
pub struct Hint {
    pub name: String,
    pub origin: Url,
}

#[derive(Default)]
struct Cancel {
    on: AtomicBool,
    wake: tokio::sync::Notify,
    /// The window closes: what came is kept.
    closing: AtomicBool,
    closes: tokio::sync::Notify,
}

/// How far [`Downloads::run`] came.
enum Came {
    Whole(Part, String),
    /// The user has to say where it goes.
    Asks,
}

/// A response that is a file, on its way from the page loader to the list. Whoever comes
/// first takes it; dropped, the connection closes.
#[derive(Clone)]
pub struct Handoff(Arc<Mutex<Option<(Download, Request)>>>);

impl Handoff {
    /// Nobody wants it: its connection is closed.
    pub fn refuse(&self) {
        self.0.lock().take();
    }

    pub(crate) fn new(d: Download, asked: Request) -> Self {
        Self(Arc::new(Mutex::new(Some((d, asked)))))
    }
}

impl PartialEq for Handoff {
    fn eq(&self, o: &Self) -> bool {
        Arc::ptr_eq(&self.0, &o.0)
    }
}

impl Eq for Handoff {}

impl std::fmt::Debug for Handoff {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Handoff")
    }
}

/// Whether a response to a document request is a file to save: the server says so, or it is
/// of a type that can't be shown.
pub fn is_file(r: &oxide_net::Response) -> bool {
    if !r.status.is_success() {
        return false;
    }
    let attachment = r.headers.get("content-disposition").is_some_and(|h| names::disposition(h.as_bytes()).attachment);
    attachment || !crate::page::can_show(r)
}

struct Shared {
    list: Mutex<List>,
    /// Something changed since the window last asked.
    news: AtomicBool,
    dir: Mutex<Option<PathBuf>>,
    /// The user says for each file where it goes.
    choose: AtomicBool,
    wake: Waker,
    net: NetClient,
    rt: tokio::runtime::Handle,
    turns: Arc<tokio::sync::Semaphore>,
    /// Every folder of a page being saved has one. It says whether the window is private.
    folders: Arc<bool>,
}

impl Shared {
    /// Where a file is from, for its mark. (The files of a private window don't say.)
    fn said<'a>(&self, url: &'a Url) -> Option<&'a Url> {
        (!*self.folders).then_some(url)
    }
}

#[derive(Default)]
struct List {
    /// Newest first.
    entries: Vec<Entry>,
    next: u64,
    /// Goes up with every change that is to be saved.
    changes: u64,
}

#[derive(Clone)]
pub struct Downloads(Arc<Shared>);

/// The user's downloads folder (`OXIDE_DOWNLOADS` says otherwise).
pub fn default_dir() -> Option<PathBuf> {
    if let Some(d) = std::env::var_os("OXIDE_DOWNLOADS").filter(|d| !d.is_empty()) {
        return Some(PathBuf::from(d));
    }
    system::downloads_folder()
}

/// What a page is saved as.
fn page_name(title: &str) -> String {
    // (Dots alone are no name, and would leave the type as one.)
    let title = if title.trim_matches(['.', ' ']).is_empty() { "page" } else { title };
    format!("{}.html", title.replace(['/', '\\'], "-"))
}

impl Downloads {
    /// `private`: files don't say where they are from, and nothing unfinished stays.
    pub(crate) fn new(dir: Option<PathBuf>, net: NetClient, rt: tokio::runtime::Handle, wake: Waker, private: bool) -> Self {
        Self(Arc::new(Shared {
            list: Mutex::default(),
            news: AtomicBool::new(false),
            dir: Mutex::new(dir),
            choose: AtomicBool::new(false),
            wake,
            net,
            rt,
            turns: Arc::new(tokio::sync::Semaphore::new(AT_A_TIME)),
            folders: Arc::new(private),
        }))
    }

    /// Where files go from now on, and whether the user is asked each time.
    pub fn set_place(&self, dir: Option<PathBuf>, choose: bool) {
        *self.0.dir.lock() = dir;
        self.0.choose.store(choose, Ordering::SeqCst);
    }

    /// Where files go.
    pub fn dir(&self) -> Option<PathBuf> {
        self.0.dir.lock().clone()
    }

    /// Something changed: the window should show it.
    fn tell(&self) {
        self.0.news.store(true, Ordering::SeqCst);
        (self.0.wake)();
    }

    /// Whether anything changed since the last call.
    pub fn take_news(&self) -> bool {
        self.0.news.swap(false, Ordering::SeqCst)
    }

    /// The list, newest first.
    pub fn items(&self) -> Vec<Item> {
        self.0.list.lock().entries.iter().map(|e| e.item.clone()).collect()
    }

    pub fn active(&self) -> usize {
        self.0.list.lock().entries.iter().filter(|e| e.item.is_active()).count()
    }

    /// Saves a response that turned out to be a file. `by`: the site whose page led there
    /// (`None`: the user did). `clicked`: the user has just done something in that page.
    pub fn offer(&self, file: &Handoff, by: Option<&str>, clicked: bool) -> bool {
        let Some((d, asked)) = file.0.lock().take() else { return false };
        let url = d.head.url.clone();
        let name = name_for(&d.head, None);
        let total = d.total();
        let again = (asked.method == oxide_net::Method::GET).then(|| Box::new(Request { destination: Destination::Download, ..asked }));
        self.add(What::Open(Box::new(d)), again, name, &url, None, by, clicked, total, false)
    }

    /// Gets `url` to save it: a link of a page with `download`, or one the user picked to
    /// save. `asker` is the document it is in.
    pub fn get(&self, url: Url, hint: Option<Hint>, asker: &oxide_net::Asker, in_frame: bool, clicked: bool) -> bool {
        self.get_with(url, hint, asker, in_frame, clicked, false)
    }

    /// Like [`Downloads::get`], for a file whose place the user wants to choose: it asks once
    /// the server has said what it is ([`Downloads::take_asks`]).
    pub fn get_as(&self, url: Url, asker: &oxide_net::Asker, in_frame: bool) -> bool {
        self.get_with(url, None, asker, in_frame, true, true)
    }

    /// Saves the page the user is on as it is now, with its pictures and styles in a folder
    /// beside it, in a place they choose.
    pub fn save_whole(&self, page: Whole, title: &str) -> bool {
        // (A title is no path.)
        let name = names::safe(&page_name(title), "");
        let url = page.url.clone();
        self.add(What::Page(Box::new(page)), None, name, &url, None, None, true, None, true)
    }

    /// Saves what the user is on, as its server sends it: `url`, in a place they choose.
    /// `asked_by`: the site that led there, as for the page itself.
    pub fn save_page(&self, url: Url, title: &str, html: bool, asked_by: Option<String>) -> bool {
        let mut req = Request { destination: Destination::Download, asked_by, ..Request::document(url.clone()) };
        // Some servers have another answer for other programs.
        req.headers.push(("accept".into(), PAGE.into()));
        // (A title is no path.)
        let name = if html { page_name(title) } else { String::new() };
        let hint = html.then(|| Hint { name, origin: url.clone() });
        let name = names::safe(&hint.as_ref().map(|h| h.name.clone()).or_else(|| names::from_url(&url)).unwrap_or_default(), "");
        let again = Some(Box::new(req.clone()));
        self.add(What::Get(Box::new(req)), again, name, &url, hint, None, true, None, true)
    }

    fn get_with(&self, url: Url, hint: Option<Hint>, asker: &oxide_net::Asker, in_frame: bool, clicked: bool, save_as: bool) -> bool {
        // As if the link was followed.
        let mut req = Request::document(url.clone());
        req.destination = Destination::Download;
        req.asked_by = Some(asker.site.clone());
        req.top_level = in_frame.then(|| asker.top.clone());
        let own = hint.as_ref().filter(|h| h.origin.origin() == url.origin()).map(|h| h.name.clone());
        let name = names::safe(&own.or_else(|| names::from_url(&url)).unwrap_or_default(), "");
        let again = Some(Box::new(req.clone()));
        self.add(What::Get(Box::new(req)), again, name, &url, hint, Some(&asker.site), clicked, None, save_as)
    }

    /// Saves something the page `by` made.
    pub fn save(&self, data: Vec<u8>, name: &str, mime: &str, by: &str, page: &Url, clicked: bool) -> bool {
        let total = Some(data.len() as u64);
        self.add(What::Data(data), None, names::safe(name, mime), page, None, Some(by), clicked, total, false)
    }

    #[allow(clippy::too_many_arguments)]
    fn add(
        &self,
        what: What,
        again: Option<Box<Request>>,
        name: String,
        url: &Url,
        hint: Option<Hint>,
        by: Option<&str>,
        clicked: bool,
        total: Option<u64>,
        save_as: bool,
    ) -> bool {
        let unasked = by.is_some() && !clicked;
        // (With "save as" it asks a moment later.)
        let choose = self.0.choose.load(Ordering::SeqCst) && !save_as;
        let ask = unasked || choose;
        let by = by.unwrap_or_default().to_string();
        let id = {
            let mut l = self.0.list.lock();
            if unasked {
                let asking = || l.entries.iter().filter(|e| e.item.state == State::Asking);
                let bytes = |e: &Entry| if let Some(What::Data(d)) = &e.what { d.len() } else { 0 };
                let new = if let What::Data(d) = &what { d.len() } else { 0 };
                if asking().count() >= ASKING
                    || asking().filter(|e| e.by == by).count() >= ASKING_PER_SITE
                    || asking().map(bytes).sum::<usize>() + new > ASKING_BYTES
                {
                    tracing::warn!(%by, "a page wanted to save too many files");
                    return false;
                }
            }
            l.next += 1;
            let id = DownloadId(l.next);
            let from = url.host_str().map_or_else(|| by.clone(), str::to_string);
            // Of what can't be had again, the address is of no use.
            let url = if again.is_some() { shown(url) } else { String::new() };
            let asked = again
                .as_ref()
                .map(|r| Asked { by: r.asked_by.clone(), top: r.top_level.as_ref().map(|u| u.origin().ascii_serialization()) });
            let item = Item {
                id,
                asked,
                program: names::is_program(&name),
                name,
                from,
                url,
                path: None,
                received: 0,
                total,
                state: if ask { State::Asking } else { State::Running },
                speed: 0.0,
                finished: None,
                choose,
                part: None,
            };
            l.entries.insert(0, Entry { hint, save_as, ..Entry::new(item, Some(what), again, by) });
            l.trim();
            l.changes += 1;
            id
        };
        if !ask {
            self.start(id);
        }
        self.tell();
        true
    }

    /// The user's yes to a file a page wants to save, and where it goes, with its name.
    /// False if that can't be.
    /// `over`: a file that is there goes.
    pub fn allow_as(&self, id: DownloadId, to: &Path, over: bool) -> bool {
        if !to.is_absolute() || to.file_name().is_none() || to.is_dir() {
            return false;
        }
        let waits = self.with(id, |e| {
            let waits = e.item.state == State::Asking;
            if waits {
                (e.to, e.over) = (Some(to.to_path_buf()), over);
            }
            waits
        });
        if waits == Some(true) {
            self.allow(id);
        }
        true
    }

    /// The files whose place the user wants to choose now, each once.
    pub fn take_asks(&self) -> Vec<DownloadId> {
        let mut l = self.0.list.lock();
        let asks =
            l.entries.iter_mut().filter_map(|e| (e.item.state == State::Asking && std::mem::take(&mut e.save_as)).then_some(e.item.id));
        asks.collect()
    }

    /// The user's yes to a file a page wants to save.
    pub fn allow(&self, id: DownloadId) {
        {
            let mut l = self.0.list.lock();
            let Some(e) = l.entries.iter_mut().find(|e| e.item.id == id && e.item.state == State::Asking) else { return };
            (e.item.state, e.item.choose) = (State::Running, false);
        }
        self.start(id);
    }

    /// Stops a download, or says no to one that asks. What came of it is deleted.
    pub fn cancel(&self, id: DownloadId) {
        {
            let mut l = self.0.list.lock();
            let Some(i) = l.entries.iter().position(|e| e.item.id == id) else { return };
            match l.entries[i].item.state {
                State::Asking => {
                    l.entries.remove(i);
                }
                State::Running => {
                    let e = &mut l.entries[i];
                    e.item.state = State::Cancelled;
                    e.item.finished = Some(SystemTime::now());
                    e.what = None;
                    e.cancel.on.store(true, Ordering::SeqCst);
                    e.cancel.wake.notify_one();
                    e.drop_part();
                }
                _ => return,
            }
            l.changes += 1;
        }
        self.tell();
    }

    /// Stops every one, as the browser closes, and waits a moment for their files. What can
    /// go on next time is kept.
    pub fn close_all(&self) {
        let private = *self.0.folders;
        let asking: Vec<DownloadId> = {
            let mut l = self.0.list.lock();
            // (Nobody could go on with them.)
            for e in l.entries.iter_mut().filter(|e| private && matches!(e.item.state, State::Failed(_))) {
                e.drop_part();
            }
            for e in l.entries.iter().filter(|e| e.item.is_active()) {
                e.cancel.closing.store(true, Ordering::SeqCst);
                e.cancel.closes.notify_one();
            }
            l.entries
                .iter()
                .filter(|e| e.item.state == State::Asking || private && e.item.state == State::Running)
                .map(|e| e.item.id)
                .collect()
        };
        asking.into_iter().for_each(|id| self.cancel(id));
        let until = Instant::now() + Duration::from_secs(3);
        let busy = || self.active() > 0 || self.0.turns.available_permits() < AT_A_TIME || Arc::strong_count(&self.0.folders) > 1;
        while busy() && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// Goes on with a download that failed, or starts it over if it can't or was cancelled.
    pub fn retry(&self, id: DownloadId) {
        {
            let mut l = self.0.list.lock();
            let Some(e) = l.entries.iter_mut().find(|e| e.item.id == id && e.item.can_retry()) else { return };
            let req = match &e.again {
                Some(r) => r.clone(),
                None => return,
            };
            e.what = Some(What::Get(req));
            e.cancel = Arc::default();
            let there = e.item.part.as_ref().map(|p| (p.have, p.total, e.item.path.clone()));
            let (received, total, path) = there.unwrap_or_default();
            e.item = Item { state: State::Running, received, total, speed: 0.0, finished: None, path, ..e.item.clone() };
            l.changes += 1;
        }
        self.start(id);
        self.tell();
    }

    /// Takes one off the list. Its file stays if it is whole.
    pub fn forget(&self, id: DownloadId) {
        let mut l = self.0.list.lock();
        l.remove_if(|e| e.item.id == id && !matches!(e.item.state, State::Running | State::Asking));
        l.changes += 1;
    }

    /// Takes those off the list that finished at or after `since` (`None`: all).
    pub fn forget_since(&self, since: Option<SystemTime>) {
        let mut l = self.0.list.lock();
        l.remove_if(|e| {
            !matches!(e.item.state, State::Running | State::Asking) && !since.is_some_and(|s| e.item.finished.is_some_and(|f| f < s))
        });
        l.changes += 1;
    }

    /// The file of a finished download, if it is still there.
    pub fn file_of(&self, id: DownloadId) -> Option<PathBuf> {
        let l = self.0.list.lock();
        let e = l.entries.iter().find(|e| e.item.id == id && e.item.state == State::Done)?;
        e.item.path.clone().filter(|p| p.is_file())
    }

    /// Opens a finished file with what Windows has for its type. A program is only opened
    /// if `sure`, which the user has to be asked for. False if it wasn't.
    pub fn open(&self, id: DownloadId, sure: bool) -> bool {
        self.file_of(id).is_some_and(|p| open_file(&p, sure))
    }

    /// Shows a finished file in its folder.
    pub fn reveal(&self, id: DownloadId) -> bool {
        self.file_of(id).inspect(|p| reveal_file(p)).is_some()
    }

    /// The finished ones to save in the profile, if anything changed since `seen`.
    pub fn changed_since(&self, seen: &mut u64) -> Option<Vec<Item>> {
        let l = self.0.list.lock();
        if std::mem::replace(seen, l.changes) == l.changes {
            return None;
        }
        Some(l.entries.iter().filter(|e| !matches!(e.item.state, State::Asking)).map(|e| e.item.clone()).collect())
    }

    /// Puts back the list of an earlier run, newest first. What was still running then has
    /// failed; what is there of it stays only if it can go on. Returns the number each had
    /// and the one it has now.
    pub fn restore(&self, mut items: Vec<Item>) -> Vec<(DownloadId, DownloadId)> {
        let mut numbers = Vec::new();
        for item in items.drain(KEPT.min(items.len())..).filter(|i| i.state != State::Done) {
            item.path.iter().for_each(|p| remove_part(p));
        }
        let mut l = self.0.list.lock();
        for mut item in items {
            if item.state == State::Running {
                item.state = State::Failed(CLOSED.into());
                item.finished.get_or_insert_with(SystemTime::now);
            }
            item.speed = 0.0;
            if !matches!(item.state, State::Done) {
                // (A path that isn't of a file of ours is none.)
                item.path = item.path.filter(|p| is_part(p));
                let there = item.path.as_deref().is_some_and(|p| item.part.as_ref().is_some_and(|k| length(p) >= Some(k.have)));
                if !there || !item.can_retry() {
                    item.part = None;
                    if let Some(p) = item.path.take() {
                        let _ = std::fs::remove_file(p);
                    }
                }
                item.received = item.part.as_ref().map_or(item.received, |p| p.have);
            }
            l.next += 1;
            numbers.push((item.id, DownloadId(l.next)));
            item.id = DownloadId(l.next);
            let again = Url::parse(&item.url)
                .ok()
                .filter(|u| matches!(u.scheme(), "http" | "https"))
                .map(|u| Box::new(ask_again(u, item.asked.as_ref())));
            l.entries.push(Entry::new(item, None, again, String::new()));
        }
        l.changes += 1;
        numbers
    }

    fn start(&self, id: DownloadId) {
        let me = self.clone();
        self.0.rt.spawn(async move {
            let turns = me.0.turns.clone();
            let Some((what, hint, cancel)) = me.with(id, |e| Some((e.what.take()?, e.hint.clone(), e.cancel.clone()))).flatten() else {
                return;
            };
            let run = async {
                let _turn = tokio::select! {
                    t = turns.acquire_owned() => t,
                    () = cancel.closes() => return Err(CLOSED.to_string()),
                };
                me.run(id, what, hint, &cancel).await
            };
            let result = tokio::select! {
                r = run => r,
                () = cancel.stopped() => return,
            };
            let mut beside = None;
            let result = match result {
                Ok(Came::Asks) => return me.tell(),
                Ok(Came::Whole(part, name)) => {
                    let over = me.with(id, |e| e.over).unwrap_or(false);
                    beside = part.beside.clone();
                    blocking(move || part.finish(&name, over)).await
                }
                Err(e) => Err(e),
            };
            let mut l = me.0.list.lock();
            // One that was cancelled stays so, even if it had just come to its end; it may
            // also have been started again since, or be off the list.
            let entry = l.entries.iter_mut().find(|e| e.item.id == id && Arc::ptr_eq(&e.cancel, &cancel));
            let Some(e) = entry.filter(|e| e.item.state == State::Running) else {
                drop(l);
                if let Ok(path) = &result {
                    let _ = std::fs::remove_file(path);
                }
                return;
            };
            {
                e.item.speed = 0.0;
                e.item.finished = Some(SystemTime::now());
                e.item.state = match result {
                    Ok(path) => {
                        if let Some(b) = beside {
                            b.keep();
                        }
                        e.item.name = path.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned());
                        e.item.program = names::is_program(&e.item.name);
                        e.item.path = Some(path);
                        e.item.total = Some(e.item.received);
                        e.item.part = None;
                        State::Done
                    }
                    Err(why) => {
                        tracing::info!(name = %e.item.name, %why, goes_on = e.item.part.is_some(), "download failed");
                        match &e.item.part {
                            Some(p) => e.item.received = p.have,
                            None => e.item.path = None,
                        }
                        State::Failed(why)
                    }
                };
            }
            l.changes += 1;
            drop(l);
            me.tell();
        });
    }

    fn with<R>(&self, id: DownloadId, f: impl FnOnce(&mut Entry) -> R) -> Option<R> {
        self.0.list.lock().entries.iter_mut().find(|e| e.item.id == id).map(f)
    }

    /// Gets all of a file. What is left to do is to give it its name.
    async fn run(&self, id: DownloadId, what: What, hint: Option<Hint>, cancel: &Cancel) -> Result<Came, String> {
        let to = self.with(id, |e| e.to.clone()).flatten();
        let usual = self.dir();
        let dir = to.as_ref().and_then(|t| Some(t.parent()?.to_path_buf())).or(usual).ok_or("there is no downloads folder")?;
        let own = to.and_then(|t| Some(t.file_name()?.to_string_lossy().into_owned()));
        let d = match what {
            What::Data(data) => {
                let name = own.or_else(|| self.with(id, |e| e.item.name.clone())).unwrap_or_default();
                let mut part = Part::create(&dir, None)?;
                self.with(id, |e| e.item.path = Some(part.path.clone()));
                let n = data.len() as u64;
                let part = blocking(move || part.write(&data).map(|()| part)).await?;
                self.with(id, |e| e.item.received = n);
                return Ok(Came::Whole(part, name));
            }
            What::Page(page) => {
                // Nobody has to be asked for its name.
                let waits = self.with(id, |e| {
                    let asks = e.save_as && e.item.is_active() && !cancel.on.load(Ordering::SeqCst);
                    if asks {
                        (e.item.state, e.item.choose, e.what) = (State::Asking, true, Some(What::Page(page.clone())));
                    }
                    asks
                });
                if waits == Some(true) {
                    return Ok(Came::Asks);
                }
                let name = own.or_else(|| self.with(id, |e| e.item.name.clone())).unwrap_or_default();
                let from = page.url.clone();
                let came = |n| {
                    self.with(id, |e| e.item.received = n);
                    self.tell();
                };
                let all = whole::save(*page, self.0.net.clone(), dir.clone(), name.clone(), self.0.folders.clone(), came);
                let (text, beside) = tokio::select! {
                    r = all => r?,
                    () = cancel.closes() => return Err(CLOSED.into()),
                };
                let mut part = Part::create(&dir, self.0.said(&from))?;
                part.beside = beside;
                self.with(id, |e| {
                    e.item.path = Some(part.path.clone());
                    e.item.received += text.len() as u64;
                });
                let part = blocking(move || part.write(text.as_bytes()).map(|()| part)).await?;
                return Ok(Came::Whole(part, name));
            }
            What::Open(d) => *d,
            What::Get(req) => {
                let (asks, kept) = self.with(id, |e| (e.save_as, e.item.part.clone().zip(e.item.path.clone()))).unwrap_or_default();
                if let Some((partial, path)) = kept {
                    match self.go_on(&req, partial, path, cancel).await? {
                        Ok((d, part, partial)) => {
                            let name = own.or_else(|| self.with(id, |e| names::safe(&e.item.name, ""))).unwrap_or_default();
                            return self.take(id, d, part, Some(partial), name, cancel).await;
                        }
                        // Another file by now, or nobody can tell.
                        Err(Some(d)) => return self.take_new(id, d, dir, own, hint, cancel).await,
                        Err(None) => {}
                    }
                    self.with(id, |e| e.item.part = None);
                }
                let d = answer(self.ask(*req, cancel).await?)?;
                if asks {
                    let name = name_for(&d.head, hint.as_ref());
                    let waits = self.with(id, |e| {
                        // (Unless the user has stopped it.)
                        if !e.item.is_active() || cancel.on.load(Ordering::SeqCst) {
                            return;
                        }
                        (e.item.program, e.item.total) = (names::is_program(&name), d.total());
                        (e.item.name, e.item.state, e.item.choose) = (name, State::Asking, true);
                        e.what = Some(What::Open(Box::new(d)));
                    });
                    return waits.map(|()| Came::Asks).ok_or_else(|| "it was taken off the list".into());
                }
                d
            }
        };
        self.take_new(id, d, dir, own, hint, cancel).await
    }

    /// Asks a server, unless the window closes meanwhile.
    async fn ask(&self, req: Request, cancel: &Cancel) -> Result<Download, String> {
        tokio::select! {
            d = self.0.net.download(req) => d.map_err(|e| e.to_string()),
            () = cancel.closes() => Err(CLOSED.into()),
        }
    }

    /// Asks for the rest of a file. If the server has another one by now, or can't tell, the
    /// inner error has the answer with all of it, if it is one. The part that is there stays
    /// unless it is of no more use.
    #[allow(clippy::type_complexity)]
    async fn go_on(
        &self,
        req: &Request,
        partial: Partial,
        path: PathBuf,
        cancel: &Cancel,
    ) -> Result<Result<(Download, Part, Partial), Option<Download>>, String> {
        let (at, have) = (path.clone(), partial.have);
        let Ok(part) = blocking(move || Part::reopen(at, have)).await else { return Ok(Err(None)) };
        let d = self.ask(partial.ask(req.clone()), cancel).await.inspect_err(|_| tracing::debug!("the rest didn't come"))?;
        if let Some(total) = partial.goes_on(&d.head).filter(|_| !d.is_encoded()) {
            tracing::info!(have, total, "a download goes on");
            system::mark(&part.path, self.0.said(&d.head.url));
            return Ok(Ok((d, part, Partial { total: Some(total), ..partial })));
        }
        match d.head.status.as_u16() {
            // Not the part that was asked for, or no such part.
            206 | 416 | 412 => {}
            200 => {
                part.delete();
                return Ok(Err(Some(d)));
            }
            // It may have the file again later.
            _ => return Err(answer(d).err().unwrap_or_else(|| "the server didn't send the file".into())),
        }
        part.delete();
        Ok(Err(None))
    }

    /// Takes a file from its start.
    async fn take_new(
        &self,
        id: DownloadId,
        d: Download,
        dir: PathBuf,
        own: Option<String>,
        hint: Option<Hint>,
        cancel: &Cancel,
    ) -> Result<Came, String> {
        let name = own.unwrap_or_else(|| name_for(&d.head, hint.as_ref()));
        let part = Part::create(&dir, self.0.said(&d.head.url))?;
        let partial = Partial::of(&d.head, d.total(), d.is_encoded()).filter(|_| self.with(id, |e| e.again.is_some()) == Some(true));
        self.take(id, d, part, partial, name, cancel).await
    }

    /// Takes what comes, to the end. `partial`: what is needed to go on if that comes early.
    async fn take(
        &self,
        id: DownloadId,
        mut d: Download,
        mut part: Part,
        mut partial: Option<Partial>,
        name: String,
        cancel: &Cancel,
    ) -> Result<Came, String> {
        let from = partial.as_ref().map_or(0, |p| p.have);
        let total = partial.as_ref().and_then(|p| p.total).or(d.total());
        self.with(id, |e| {
            e.item.name = name.clone();
            e.item.program = names::is_program(&name);
            (e.item.total, e.item.received) = (total, from);
            e.item.path = Some(part.path.clone());
            // (Nothing of it is there yet that lasts.)
            e.item.part = partial.clone().filter(|p| p.have > 0);
        });
        // So that a crash leaves nothing behind: the list knows of the part file.
        self.0.list.lock().changes += 1;
        self.tell();
        let (mut got, mut gathered) = (from, Vec::new());
        let (mut told, mut at_told) = (Instant::now(), from);
        let mut safe = Instant::now();
        let end = loop {
            let chunk = tokio::select! {
                c = d.chunk() => c.map_err(|e| match e {
                    oxide_net::NetError::Http(e) => {
                        tracing::info!(error = %e, "a download broke off");
                        "the connection was lost".into()
                    }
                    e => e.to_string(),
                }),
                () = cancel.closes() => Err(CLOSED.into()),
            };
            let ended = !matches!(chunk, Ok(Some(_)));
            let failed: Option<String> = match chunk {
                // It isn't that file, then.
                Ok(Some(c)) if partial.as_ref().is_some_and(|p| p.total.is_some_and(|t| got + c.len() as u64 > t)) => {
                    partial = None;
                    Some("the server sent more than the file has".into())
                }
                Ok(Some(c)) => {
                    got += c.len() as u64;
                    gathered.extend_from_slice(&c);
                    None
                }
                Ok(None) if partial.as_ref().is_some_and(|p| p.total.is_some_and(|t| t != got)) => {
                    Some("the connection ended before the file did".into())
                }
                Ok(None) => None,
                Err(e) => Some(e),
            };
            let over = ended || failed.is_some();
            // What has come is worth keeping, and is noted once it lasts.
            let keep = partial.is_some() && got > 0 && (failed.is_some() || safe.elapsed() >= SAFE_EVERY);
            if gathered.len() >= WRITE || (over || keep) && !gathered.is_empty() {
                let data = std::mem::take(&mut gathered);
                part = blocking(move || part.write(&data).map(|()| part)).await?;
            }
            if keep && let Some(p) = &mut partial {
                part = blocking(move || part.sync().map(|()| part)).await?;
                p.have = got;
                part.keep = true;
                safe = Instant::now();
                let mut l = self.0.list.lock();
                if let Some(e) = l.entries.iter_mut().find(|e| e.item.id == id) {
                    e.item.part = Some(p.clone());
                    l.changes += 1;
                }
            }
            let passed = told.elapsed();
            if over || passed >= Duration::from_millis(150) {
                let lately = (got - at_told) as f64 / passed.as_secs_f64().max(0.001);
                self.with(id, |e| {
                    e.item.received = got;
                    e.item.speed = if e.item.speed == 0.0 { lately } else { e.item.speed * 0.8 + lately * 0.2 };
                });
                (told, at_told) = (Instant::now(), got);
                self.tell();
            }
            match failed {
                Some(why) => break Err(why),
                None if over => break Ok(()),
                None => {}
            }
        };
        match end {
            Ok(()) => Ok(Came::Whole(part, name)),
            Err(why) => {
                part.keep = partial.is_some_and(|p| p.have > 0);
                if !part.keep {
                    self.with(id, |e| e.item.part = None);
                }
                Err(why)
            }
        }
    }
}

/// An answer that has a file, or what the server says instead.
fn answer(d: Download) -> Result<Download, String> {
    match d.head.status.as_u16() {
        206 => Err("the server sent only a part of it".into()),
        200..=299 => Ok(d),
        404 | 410 => Err("the server doesn't have this file".into()),
        401 | 403 => Err("the server didn't allow it".into()),
        n => Err(format!("the server answered with an error ({n})")),
    }
}

/// The request for an address that was asked for in an earlier run.
fn ask_again(url: Url, asked: Option<&Asked>) -> Request {
    let mut req = Request { destination: Destination::Download, ..Request::document(url) };
    match asked.map(|a| (&a.by, a.top.as_deref().map(Url::parse))) {
        Some((by, None)) => req.asked_by = by.clone(),
        Some((by, Some(Ok(top)))) => (req.asked_by, req.top_level) = (by.clone(), Some(top)),
        // Not known: then it is nobody's, and goes without cookies.
        _ => (req.asked_by, req.credentials) = (Some(String::new()), false),
    }
    req
}

impl List {
    /// Keeps the list to a length, never at the cost of what still runs or asks.
    fn trim(&mut self) {
        while self.entries.len() > KEPT {
            let Some(i) = self.entries.iter().rposition(|e| !matches!(e.item.state, State::Running | State::Asking)) else { return };
            self.entries.remove(i).drop_part();
        }
    }

    /// Takes entries off the list, and what is there of files that aren't whole.
    fn remove_if(&mut self, goes: impl Fn(&Entry) -> bool) {
        for e in self.entries.extract_if(.., |e| goes(e)) {
            { e }.drop_part();
        }
    }
}

impl Cancel {
    async fn stopped(&self) {
        while !self.on.load(Ordering::SeqCst) {
            self.wake.notified().await;
        }
    }

    async fn closes(&self) {
        while !self.closing.load(Ordering::SeqCst) {
            self.closes.notified().await;
        }
    }
}

async fn blocking<T: Send + 'static>(f: impl FnOnce() -> Result<T, String> + Send + 'static) -> Result<T, String> {
    tokio::task::spawn_blocking(f).await.map_err(|_| "it couldn't be written".to_string())?
}

/// The name a response gets: the server's, the page's for its own files, the address's.
fn name_for(head: &oxide_net::Response, hint: Option<&Hint>) -> String {
    let theirs = head.headers.get("content-disposition").and_then(|h| names::disposition(h.as_bytes()).name);
    let own = || hint.filter(|h| h.origin.origin() == head.url.origin()).map(|h| h.name.clone()).filter(|n| !n.trim().is_empty());
    let name = theirs.or_else(own).or_else(|| names::from_url(&head.url)).unwrap_or_default();
    names::safe(&name, head.content_type().unwrap_or(""))
}

/// An address to show and keep: without what signs one in.
fn shown(url: &Url) -> String {
    let mut u = url.clone();
    let _ = u.set_username("");
    let _ = u.set_password(None);
    if matches!(u.scheme(), "data" | "blob") { String::new() } else { u.into() }
}

/// The ending of a file that isn't complete.
const PART: &str = "oxide-part";

/// What a page is asked for with.
const PAGE: &str = "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8";

/// Whether a path is of an unfinished file of ours.
fn is_part(p: &Path) -> bool {
    p.is_absolute() && p.extension().is_some_and(|e| e == PART)
}

/// Deletes an unfinished file, if it is one of ours.
pub(crate) fn remove_part(p: &Path) {
    if is_part(p) {
        let _ = std::fs::remove_file(p);
    }
}

/// The length of a plain file (a link to one is none).
fn length(p: &Path) -> Option<u64> {
    p.symlink_metadata().ok().filter(|m| m.is_file()).map(|m| m.len())
}

/// A file that isn't complete. It is deleted unless it is finished or can go on.
struct Part {
    path: PathBuf,
    file: Option<std::fs::File>,
    keep: bool,
    /// What goes with it if it does.
    beside: Option<Arc<whole::Beside>>,
}

impl Part {
    fn create(dir: &Path, from: Option<&Url>) -> Result<Self, String> {
        std::fs::create_dir_all(dir).map_err(|e| format!("the downloads folder can't be used ({e})"))?;
        for n in 0..100u32 {
            let tag = SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos() as u64)
                .wrapping_add(u64::from(n) * 7919);
            let path = dir.join(format!("Unfinished {:08x}.{PART}", (tag ^ (tag >> 32)) as u32));
            match std::fs::OpenOptions::new().write(true).create_new(true).open(&path) {
                Ok(file) => {
                    let part = Self { path, file: Some(file), keep: false, beside: None };
                    system::mark(&part.path, from);
                    return Ok(part);
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(format!("the file can't be written ({e})")),
            }
        }
        Err("the file can't be written".into())
    }

    /// Opens one that is there, to go on after its first `have` bytes: what follows them may
    /// not have lasted.
    fn reopen(path: PathBuf, have: u64) -> Result<Self, String> {
        use std::io::{Seek, SeekFrom};
        let bad = |e: std::io::Error| format!("the file can't be written ({e})");
        if !is_part(&path) || length(&path).is_none_or(|n| n < have) {
            return Err("what was there of it is gone".into());
        }
        let mut file = std::fs::OpenOptions::new().write(true).open(&path).map_err(bad)?;
        file.set_len(have).and_then(|()| file.seek(SeekFrom::End(0))).map_err(bad)?;
        Ok(Self { path, file: Some(file), keep: true, beside: None })
    }

    /// Makes what was written last.
    fn sync(&mut self) -> Result<(), String> {
        self.file.as_ref().map_or(Ok(()), std::fs::File::sync_data).map_err(|e| format!("the file can't be written ({e})"))
    }

    fn delete(mut self) {
        self.keep = false;
    }

    fn write(&mut self, data: &[u8]) -> Result<(), String> {
        let f = self.file.as_mut().ok_or("the file is closed")?;
        f.write_all(data).map_err(|e| match e.kind() {
            std::io::ErrorKind::StorageFull => "the disk is full".into(),
            _ => format!("the file can't be written ({e})"),
        })
    }

    /// Gives it its name, or the next free one like it (`over`: that one).
    fn finish(mut self, name: &str, over: bool) -> Result<PathBuf, String> {
        // Windows moves no open file.
        self.file = None;
        self.keep = false;
        let dir = self.path.parent().ok_or("no folder")?.to_path_buf();
        for n in 0..10_000 {
            let to = dir.join(if n == 0 { name.to_string() } else { names::numbered(name, n) });
            let moved = if over { std::fs::rename(&self.path, &to) } else { system::move_new(&self.path, &to) };
            match moved {
                Err(e) if over => return Err(format!("the file there couldn't be replaced ({e})")),
                Ok(()) => {
                    self.path = PathBuf::new();
                    return Ok(to);
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists || to.symlink_metadata().is_ok() => {}
                Err(e) => return Err(format!("the file couldn't get its name ({e})")),
            }
        }
        Err("there are too many files of that name".into())
    }
}

impl Drop for Part {
    fn drop(&mut self) {
        self.file = None;
        if !self.keep && !self.path.as_os_str().is_empty() {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

/// What the operating system does for downloads.
mod system {
    use std::path::{Path, PathBuf};

    use url::Url;

    /// Notes that the file is from the internet, and from where: only the server, as the
    /// whole address can hold secrets. A disk that can't (FAT) has files without it.
    pub fn mark(file: &Path, from: Option<&Url>) {
        if !cfg!(windows) {
            return;
        }
        let host = from.filter(|u| u.origin().is_tuple()).map(|u| format!("HostUrl={}/\r\n", u.origin().ascii_serialization()));
        let mut stream = file.as_os_str().to_owned();
        stream.push(":Zone.Identifier");
        let text = format!("[ZoneTransfer]\r\nZoneId=3\r\n{}", host.unwrap_or_else(|| "HostUrl=about:internet\r\n".into()));
        if let Err(e) = std::fs::write(stream, text) {
            tracing::warn!(error = %e, "a download couldn't be marked as from the internet");
        }
    }

    #[cfg(windows)]
    fn wide(s: &std::ffi::OsStr) -> Vec<u16> {
        use std::os::windows::ffi::OsStrExt;
        s.encode_wide().chain([0]).collect()
    }

    /// Moves a file to a name that isn't taken.
    #[cfg(windows)]
    pub fn move_new(from: &Path, to: &Path) -> std::io::Result<()> {
        let (a, b) = (wide(from.as_os_str()), wide(to.as_os_str()));
        // SAFETY: two strings that end in 0. Without flags, a file that is there stays.
        if unsafe { windows_sys::Win32::Storage::FileSystem::MoveFileExW(a.as_ptr(), b.as_ptr(), 0) } == 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(())
    }

    #[cfg(not(windows))]
    pub fn move_new(from: &Path, to: &Path) -> std::io::Result<()> {
        std::fs::hard_link(from, to)?;
        std::fs::remove_file(from)
    }

    #[cfg(windows)]
    pub fn downloads_folder() -> Option<PathBuf> {
        use std::os::windows::ffi::OsStringExt;
        use windows_sys::Win32::System::Com::CoTaskMemFree;
        use windows_sys::Win32::UI::Shell::{FOLDERID_Downloads, SHGetKnownFolderPath};
        let mut p = std::ptr::null_mut();
        // SAFETY: gives a string that ends in 0 and is freed here, also when it fails.
        unsafe {
            let ok = SHGetKnownFolderPath(&FOLDERID_Downloads, 0, std::ptr::null_mut(), &mut p) >= 0 && !p.is_null();
            let path = ok.then(|| {
                let len = (0..).take_while(|&i| *p.add(i) != 0).count();
                PathBuf::from(std::ffi::OsString::from_wide(std::slice::from_raw_parts(p, len)))
            });
            CoTaskMemFree(p.cast());
            path
        }
    }

    #[cfg(not(windows))]
    pub fn downloads_folder() -> Option<PathBuf> {
        std::env::var_os("HOME").map(|h| PathBuf::from(h).join("Downloads"))
    }

    /// Opens a file as a double click does. Windows warns about programs that are marked.
    #[cfg(windows)]
    pub fn open(file: &Path) {
        use windows_sys::Win32::System::Com::{COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoUninitialize};
        use windows_sys::Win32::UI::Shell::ShellExecuteW;
        let path = wide(file.as_os_str());
        let dir = wide(file.parent().unwrap_or(Path::new("")).as_os_str());
        // On a thread of its own: it may show questions and wait for them.
        let _ = std::thread::Builder::new().name("oxide-open".into()).spawn(move || {
            let verb = wide(std::ffi::OsStr::new("open"));
            // SAFETY: strings that end in 0; COM is left as it was entered.
            unsafe {
                let com = CoInitializeEx(std::ptr::null(), (COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) as u32) >= 0;
                let r = ShellExecuteW(std::ptr::null_mut(), verb.as_ptr(), path.as_ptr(), std::ptr::null(), dir.as_ptr(), 1);
                if r as usize <= 32 {
                    tracing::warn!(code = r as usize, "a download couldn't be opened");
                }
                if com {
                    CoUninitialize();
                }
            }
        });
    }

    #[cfg(windows)]
    pub fn reveal(file: &Path) {
        use std::os::windows::process::CommandExt;
        let explorer =
            std::env::var_os("SystemRoot").map_or_else(|| PathBuf::from("explorer.exe"), |r| PathBuf::from(r).join("explorer.exe"));
        // A name can't hold quotes, so it can't end this argument.
        let mut arg = std::ffi::OsString::from("/select,\"");
        arg.push(file.as_os_str());
        arg.push("\"");
        if let Err(e) = std::process::Command::new(explorer).raw_arg(arg).spawn() {
            tracing::warn!(error = %e, "the folder couldn't be shown");
        }
    }

    #[cfg(not(windows))]
    pub fn open(file: &Path) {
        let _ = std::process::Command::new(if cfg!(target_os = "macos") { "open" } else { "xdg-open" }).arg(file).spawn();
    }

    #[cfg(not(windows))]
    pub fn reveal(file: &Path) {
        if let Some(d) = file.parent() {
            open(d);
        }
    }
}

#[cfg(test)]
mod tests;
