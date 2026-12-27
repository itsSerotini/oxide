//! The ad blocker: which requests are not made, by filter lists in the format of
//! Adblock Plus (EasyList and others), matched by Brave's `adblock`.
//!
//! - **Lists are data from the internet.** One is used only if it reads like a list of a
//!   sensible size ([`check`]), and takes the place of the last good copy only then. A list
//!   can keep requests from being made, take parameters out of their addresses, and hide
//!   elements or style them, and no more: what else the format has (scripts to inject,
//!   requests to answer with something else) is left out.
//! - **Nothing waits for the network.** The copies on disk are read as the browser starts;
//!   a page that is faster waits a moment for them. Without any, nothing is blocked until
//!   the lists have arrived.
//! - **Every request passes here**, also each address it is redirected to: see
//!   [`crate::NetClient`]. The page of a tab itself is never blocked, nor what the user saves.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime};

use adblock::cosmetic_filter_cache::ProceduralOrActionFilter;
use adblock::lists::{ExpiresInterval, FilterSet, ParseOptions, read_list_metadata};
use adblock::{Engine, request::Request as AdRequest};
use parking_lot::{Mutex, RwLock};
use url::Url;

use crate::client::{Destination, NetClient, Request};
use crate::cookies::site_of;

/// A list and where it is kept up to date.
struct Source {
    /// Its name in the settings, and its file's, without the ending.
    file: &'static str,
    title: &'static str,
    about: &'static str,
    url: &'static str,
}

/// By the EasyList authors (<https://easylist.to/>) and those who write its companions,
/// under GPL 3 or CC BY-SA 3.0. Oxide doesn't contain them; it gets them for the user.
const SOURCES: [Source; 15] = [
    Source {
        file: "easylist",
        title: "EasyList",
        about: "Ads, on sites in English and most others",
        url: "https://easylist.to/easylist/easylist.txt",
    },
    Source { file: "easyprivacy", title: "EasyPrivacy", about: "Trackers", url: "https://easylist.to/easylist/easyprivacy.txt" },
    Source {
        file: "annoyances",
        title: "Fanboy's Annoyances",
        about: "Cookie notices, boxes over pages, social buttons",
        url: "https://easylist.to/easylist/fanboy-annoyance.txt",
    },
    Source {
        file: "social",
        title: "Fanboy's Social",
        about: "Buttons and boxes of social networks",
        url: "https://easylist.to/easylist/fanboy-social.txt",
    },
    Source {
        file: "antiadblock",
        title: "Adblock Warning Removal",
        about: "Notes that ask to turn the blocker off",
        url: "https://easylist-downloads.adblockplus.org/antiadblockfilters.txt",
    },
    Source {
        file: "portuguese",
        title: "EasyList Portuguese",
        about: "Ads on sites in Portuguese",
        url: "https://easylist-downloads.adblockplus.org/easylistportuguese.txt",
    },
    Source {
        file: "spanish",
        title: "EasyList Spanish",
        about: "Ads on sites in Spanish",
        url: "https://easylist-downloads.adblockplus.org/easylistspanish.txt",
    },
    Source {
        file: "german",
        title: "EasyList Germany",
        about: "Ads on sites in German",
        url: "https://easylist.to/easylistgermany/easylistgermany.txt",
    },
    Source {
        file: "french",
        title: "Liste FR",
        about: "Ads on sites in French",
        url: "https://easylist-downloads.adblockplus.org/liste_fr.txt",
    },
    Source {
        file: "italian",
        title: "EasyList Italy",
        about: "Ads on sites in Italian",
        url: "https://easylist-downloads.adblockplus.org/easylistitaly.txt",
    },
    Source {
        file: "dutch",
        title: "EasyList Dutch",
        about: "Ads on sites in Dutch",
        url: "https://easylist-downloads.adblockplus.org/easylistdutch.txt",
    },
    Source {
        file: "polish",
        title: "EasyList Polish",
        about: "Ads on sites in Polish",
        url: "https://easylist-downloads.adblockplus.org/easylistpolish.txt",
    },
    Source {
        file: "chinese",
        title: "EasyList China",
        about: "Ads on sites in Chinese",
        url: "https://easylist-downloads.adblockplus.org/easylistchina.txt",
    },
    Source {
        file: "russian",
        title: "RU AdList",
        about: "Ads on sites in Russian and Ukrainian",
        url: "https://easylist-downloads.adblockplus.org/advblock.txt",
    },
    Source {
        file: "arabic",
        title: "Liste AR",
        about: "Ads on sites in Arabic",
        url: "https://easylist-downloads.adblockplus.org/Liste_AR.txt",
    },
];

/// The names of the lists Oxide knows.
pub fn list_names() -> &'static [&'static str] {
    static NAMES: std::sync::LazyLock<Vec<&'static str>> = std::sync::LazyLock::new(|| SOURCES.iter().map(|s| s.file).collect());
    &NAMES
}

/// What a list Oxide knows is called, and what it is for.
pub fn about(name: &str) -> Option<(&'static str, &'static str)> {
    SOURCES.iter().find(|s| s.file == name).map(|s| (s.title, s.about))
}

/// What requests are matched with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Lists {
    /// Names of lists Oxide knows.
    pub known: Vec<String>,
    /// `https:` addresses of others.
    pub own: Vec<String>,
    /// The user's rules.
    pub rules: Vec<String>,
}

impl Default for Lists {
    fn default() -> Self {
        Self { known: vec!["easylist".into(), "easyprivacy".into()], own: Vec::new(), rules: Vec::new() }
    }
}

/// A list in use, on disk.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Kept {
    file: String,
    title: String,
    url: String,
    /// Anyone's: it may be short, and need not say what it is.
    own: bool,
}

impl Kept {
    /// Its name in the settings, or its address.
    fn name(&self) -> &str {
        if self.own { &self.url } else { &self.file }
    }
}

impl Status {
    /// Says of all lists what is known of each.
    fn sum_up(&mut self, dir: &Path, kept: &[Kept]) {
        self.updated = kept.iter().map(|k| checked(dir, k)).min().flatten();
        let title = |name: &str| kept.iter().find(|k| k.name() == name).map_or("", |k| k.title.as_str());
        self.problem = self.lists.iter().find_map(|l| Some(format!("{}: {}", title(&l.name), l.problem.as_ref()?)));
    }
}

impl Lists {
    fn kept(&self) -> Vec<Kept> {
        let known = SOURCES.iter().filter(|s| self.known.iter().any(|n| n == s.file));
        let mut all: Vec<Kept> =
            known.map(|s| Kept { file: s.file.into(), title: s.title.into(), url: s.url.into(), own: false }).collect();
        for url in self.own.iter().take(MOST_OWN) {
            let k = Kept { file: format!("{OWN}{:016x}", name_of(url)), title: short_title(url), url: url.clone(), own: true };
            if !all.contains(&k) {
                all.push(k);
            }
        }
        all
    }
}

/// The most lists of the user's own that count.
pub const MOST_OWN: usize = 32;
/// How many lists are read at the same time.
const AT_ONCE: usize = 4;

/// How files of the user's own lists begin.
const OWN: &str = "own-";

/// A name for an address that stays the same (FNV-1a).
fn name_of(url: &str) -> u64 {
    url.bytes().fold(0xcbf2_9ce4_8422_2325, |h, b| (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3))
}

fn short_title(url: &str) -> String {
    let Ok(u) = Url::parse(url) else { return url.into() };
    let file = u.path_segments().and_then(|mut s| s.next_back()).unwrap_or_default();
    format!("{file} ({})", u.host_str().unwrap_or_default()).trim_start().to_string()
}

/// The most a list may be.
const MAX_LIST: usize = 24 << 20;
/// Fewer rules than this are an error page or the start of a list.
const MIN_RULES: usize = 1000;
/// How long a request waits for the lists as the browser starts.
const START_WAIT: Duration = Duration::from_secs(2);
/// How long getting a list may take.
const GET_WAIT: Duration = Duration::from_secs(180);
/// How much of a request's address is matched.
const MAX_ADDRESS: usize = 8 << 10;
/// How long the lists may still change before they are read: the user may be writing rules.
const CHANGE_WAIT: Duration = Duration::from_millis(500);
/// How often a list is asked for, whatever it says, and how often if it says nothing.
const OFTEN: Duration = Duration::from_secs(12 * 3600);
const SELDOM: Duration = Duration::from_secs(14 * 86400);
const USUALLY: Duration = Duration::from_secs(4 * 86400);
/// After a failure: first soon, then ever later.
const RETRY: Duration = Duration::from_secs(60);
const RETRY_MOST: Duration = Duration::from_secs(6 * 3600);

/// What the window tells about the lists.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Status {
    /// Rules in use.
    pub rules: usize,
    /// When all lists were last known to be current.
    pub updated: Option<SystemTime>,
    pub updating: bool,
    /// Why the last update didn't work.
    pub problem: Option<String>,
    /// Each list in use.
    pub lists: Vec<ListStatus>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ListStatus {
    /// Its name in the settings, or its address.
    pub name: String,
    /// `None`: it isn't here yet.
    pub rules: Option<usize>,
    pub problem: Option<String>,
}

/// Why a request wasn't made.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct BlockedBy {
    /// What the list is called.
    pub list: Arc<str>,
    /// The rule, if it is the user's own.
    pub rule: Option<String>,
}

/// What the user's own rules are called where lists are named.
pub const MY_RULES: &str = "My rules";

/// What to hide on a page.
#[derive(Debug, Default)]
pub struct Hide {
    pub selectors: Vec<String>,
    /// Selectors, and what is declared for them instead (`:style()`).
    pub styles: Vec<(String, String)>,
    /// Selectors that must not be hidden there.
    exceptions: HashSet<String>,
    /// The lists hide nothing there but what they name for that site.
    pub only_named: bool,
}

#[derive(Clone)]
pub struct Filters(Arc<Shared>);

/// A list that is ready for use.
struct Compiled {
    title: Arc<str>,
    engine: Engine,
    rules: usize,
    /// What it was made from: its file and that one's time, or the user's rules.
    from: (String, Option<SystemTime>),
    /// What it hides wherever it isn't told not to.
    everywhere: HashSet<String>,
}

type Engines = Arc<Vec<Arc<Compiled>>>;

struct Shared {
    dir: Option<PathBuf>,
    /// The files are somebody else's: they are read, and neither changed nor got anew.
    only_reads: bool,
    lists: Mutex<Lists>,
    /// `lists` isn't what is in use.
    changed: AtomicBool,
    engines: RwLock<Engines>,
    /// The copies on disk are still being read.
    reading: tokio::sync::watch::Sender<bool>,
    off: AtomicBool,
    /// Sites whose pages are left alone ([`site_of`]).
    off_sites: RwLock<HashSet<String>>,
    status: Mutex<Status>,
    /// Something for the updates to look at.
    now: tokio::sync::Notify,
    /// The user wants one, due or not.
    asked: AtomicBool,
}

impl std::fmt::Debug for Filters {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("Filters").field(&*self.0.status.lock()).finish()
    }
}

impl Filters {
    /// Keeps its lists in `dir`. They are read, and kept up to date, from [`Filters::start`] on.
    pub fn new(dir: PathBuf) -> Self {
        let some = Lists::default().kept().iter().any(|s| path(&dir, s).exists());
        Self::with(Some(dir), some, false)
    }

    /// The same for a private window: it uses the lists that are there, and writes nothing.
    pub fn reader(dir: PathBuf) -> Self {
        let some = Lists::default().kept().iter().any(|s| path(&dir, s).exists());
        Self::with(Some(dir), some, true)
    }

    /// With these rules, for good.
    pub fn of_rules(rules: &str) -> Self {
        let me = Self::with(None, false, false);
        me.put(build("test".into(), rules, (String::new(), None), false).into_iter().map(Arc::new).collect());
        me
    }

    fn with(dir: Option<PathBuf>, reading: bool, only_reads: bool) -> Self {
        Self(Arc::new(Shared {
            dir,
            only_reads,
            lists: Mutex::default(),
            changed: AtomicBool::new(false),
            engines: RwLock::default(),
            reading: tokio::sync::watch::Sender::new(reading),
            off: AtomicBool::new(false),
            off_sites: RwLock::default(),
            status: Mutex::default(),
            now: tokio::sync::Notify::new(),
            asked: AtomicBool::new(false),
        }))
    }

    /// Reads the lists there are, and then gets new ones when it is time. `changed` is
    /// called when [`Filters::status`] is new. `net` must not be filtered itself.
    pub fn start(&self, rt: &tokio::runtime::Handle, net: NetClient, changed: Arc<dyn Fn() + Send + Sync>) {
        let Some(dir) = self.0.dir.clone() else { return };
        let me = self.clone();
        me.0.status.lock().updating = true;
        rt.spawn(async move {
            me.reload(&dir).await;
            me.0.reading.send_replace(false);
            changed();
            let mut retry = RETRY;
            let mut again = std::time::Instant::now();
            let mut wait = Duration::ZERO;
            loop {
                tokio::select! {
                    () = me.0.now.notified() => {}
                    () = tokio::time::sleep(wait) => {}
                }
                if me.0.changed.swap(false, Ordering::Relaxed) {
                    while tokio::time::timeout(CHANGE_WAIT, me.0.now.notified()).await.is_ok() {}
                    me.0.changed.store(false, Ordering::Relaxed);
                    me.reload(&dir).await;
                    me.0.reading.send_replace(false);
                    changed();
                }
                let asked = me.0.asked.swap(false, Ordering::Relaxed);
                let late = std::time::Instant::now() >= again;
                let kept = me.0.lists.lock().kept();
                // While it is off, nothing is asked of anyone.
                let may = |k: &Kept| !me.0.only_reads && (asked || me.is_on() && me.wants(&dir, k, late));
                let wanted: Vec<Kept> = kept.into_iter().filter(may).collect();
                if !wanted.is_empty() {
                    me.0.status.lock().updating = true;
                    changed();
                    me.update(&net, &dir, &wanted).await;
                    if let Some(p) = &me.0.status.lock().problem {
                        tracing::warn!(problem = %p, "the filter lists couldn't be updated");
                    }
                    if late || asked {
                        again = std::time::Instant::now() + retry;
                        retry = (retry * 2).min(RETRY_MOST);
                    }
                }
                me.0.status.lock().updating = false;
                changed();
                if me.0.status.lock().problem.is_none() {
                    retry = RETRY;
                }
                wait = me.rest(&dir, again);
            }
        });
    }

    /// The lists to use from now on. They are read, and got, soon ([`Filters::start`]).
    pub fn set_lists(&self, lists: Lists) {
        let mut now = self.0.lists.lock();
        if *now == lists {
            return;
        }
        // Requests that come before they are read wait for them.
        if let Some(dir) = &self.0.dir
            && (!lists.rules.is_empty() || lists.kept().iter().any(|k| path(dir, k).exists()))
        {
            self.0.reading.send_replace(true);
        }
        *now = lists;
        self.0.changed.store(true, Ordering::Relaxed);
        self.0.now.notify_one();
    }

    /// Asks for new lists now.
    pub fn update_now(&self) {
        self.0.asked.store(true, Ordering::Relaxed);
        self.0.now.notify_one();
    }

    pub fn status(&self) -> Status {
        self.0.status.lock().clone()
    }

    pub fn is_on(&self) -> bool {
        !self.0.off.load(Ordering::Relaxed)
    }

    pub fn set_on(&self, on: bool) {
        self.0.off.store(!on, Ordering::Relaxed);
        // Lists may be due that nobody wanted while it was off.
        self.0.now.notify_one();
    }

    /// Whether pages of `top`'s site are filtered.
    pub fn is_on_for(&self, top: &Url) -> bool {
        self.is_on() && !self.0.off_sites.read().contains(&site_of(top))
    }

    /// The sites it is turned off for.
    pub fn off_sites(&self) -> Vec<String> {
        let mut v: Vec<String> = self.0.off_sites.read().iter().cloned().collect();
        v.sort();
        v
    }

    pub fn set_off_sites(&self, sites: impl IntoIterator<Item = String>) {
        *self.0.off_sites.write() = sites.into_iter().collect();
    }

    /// Turns it on or off for the site of `top`.
    pub fn set_on_for(&self, top: &Url, on: bool) {
        let site = site_of(top);
        let mut sites = self.0.off_sites.write();
        if on {
            sites.remove(&site);
        } else {
            sites.insert(site);
        }
    }

    /// The lists, once they are read. Requests wait for that, though not long.
    async fn engines(&self) -> Engines {
        let mut reading = self.0.reading.subscribe();
        if *reading.borrow() {
            let _ = tokio::time::timeout(START_WAIT, reading.wait_for(|r| !r)).await;
        }
        self.0.engines.read().clone()
    }

    /// What the lists say about a request of a page. `top`: the page the user is on, whose
    /// site may be left alone. `document`: what asks, which rules go by. (`None`: this is the
    /// page itself, which is never blocked.)
    pub(crate) async fn judge(&self, url: &Url, destination: Destination, by: Option<(&Url, &Url)>, method: &str) -> Verdict {
        let Some(kind) = (if by.is_some() { kind(destination) } else { Some("main_frame") }) else { return Verdict::Passes };
        let (top, document) = by.unwrap_or((url, url));
        if !self.is_on_for(top) || by.is_none() && url.query().is_none() {
            return Verdict::Passes;
        }
        let engines = self.engines().await;
        // Rules look at the start of an address; a page may make it megabytes long.
        let whole = url.as_str().len() <= MAX_ADDRESS;
        let address = &url.as_str()[..url.as_str().len().min(MAX_ADDRESS)];
        // Lists and addresses are both from strangers: a fault in matching blocks nothing.
        let matched = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let r = AdRequest::new(address, document.as_str(), kind, method).ok()?;
            if by.is_some()
                && let Some(by) = matching(&engines, &r)
            {
                return Some(Verdict::Blocked(by));
            }
            // (What a form sends stays as it is.)
            if whole && url.query().is_some() && matches!(method, "GET" | "HEAD") {
                return without_params(&engines, url, document.as_str(), kind, method);
            }
            None
        }));
        matched
            .unwrap_or_else(|_| {
                tracing::warn!(%url, "the ad blocker failed");
                None
            })
            .unwrap_or(Verdict::Passes)
    }

    #[cfg(test)]
    async fn blocks(&self, url: &Url, destination: Destination, top: &Url, document: &Url, method: &str) -> Option<BlockedBy> {
        match self.judge(url, destination, Some((top, document)), method).await {
            Verdict::Blocked(by) => Some(by),
            _ => None,
        }
    }

    /// What to hide in a document, whatever is in it. `None` if nothing is.
    pub async fn hide(&self, document: &Url, top: &Url) -> Option<Hide> {
        if !self.is_on_for(top) || !matches!(document.scheme(), "http" | "https") {
            return None;
        }
        let engines = self.engines().await;
        if engines.is_empty() {
            return None;
        }
        let document = document.to_string();
        // Off the threads that serve the network. A panic there only fails the task.
        let find = move || {
            let all: Vec<_> = engines.iter().map(|c| (c, c.engine.url_cosmetic_resources(&document))).collect();
            // What one list says not to hide, the others don't either.
            let only_named = all.iter().any(|(_, r)| r.generichide);
            let exceptions: HashSet<String> = all.iter().flat_map(|(_, r)| r.exceptions.iter().cloned()).collect();
            let mut selectors: Vec<String> = Vec::new();
            let mut styles: Vec<(String, String)> = Vec::new();
            for (c, r) in all {
                let read = |j: &String| serde_json::from_str::<ProceduralOrActionFilter>(j).ok()?.as_css();
                styles.extend(r.procedural_actions.iter().filter_map(read).filter(|(s, _)| !exceptions.contains(s)));
                let mine = r.hide_selectors.into_iter();
                selectors.extend(mine.filter(|s| !(exceptions.contains(s) || only_named && c.everywhere.contains(s))));
            }
            Hide { selectors, styles, exceptions, only_named }
        };
        tokio::task::spawn_blocking(find).await.ok()
    }

    /// What more to hide in it, now that it has elements of these classes and ids.
    pub fn hide_more<'a>(
        &self,
        hide: &Hide,
        classes: impl IntoIterator<Item = &'a str>,
        ids: impl IntoIterator<Item = &'a str>,
    ) -> Vec<String> {
        if hide.only_named {
            return Vec::new();
        }
        let engines = self.0.engines.read().clone();
        let (classes, ids): (Vec<&str>, Vec<&str>) = (classes.into_iter().collect(), ids.into_iter().collect());
        let find = || engines.iter().flat_map(|c| c.engine.hidden_class_id_selectors(&classes, &ids, &hide.exceptions)).collect();
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(find)).unwrap_or_default()
    }

    fn put(&self, engines: Vec<Arc<Compiled>>) {
        self.0.status.lock().rules = engines.iter().map(|c| c.rules).sum();
        *self.0.engines.write() = Arc::new(engines);
    }

    /// Uses the lists on disk, and the user's rules. What hasn't changed isn't compiled again.
    async fn reload(&self, dir: &Path) {
        let t = std::time::Instant::now();
        // (One lock after the other: `set_lists` has both, the other way round.)
        let lists = self.0.lists.lock().clone();
        let (from, old) = (dir.to_path_buf(), self.0.engines.read().clone());
        let kept = lists.kept();
        let of = kept.clone();
        let only_reads = self.0.only_reads;
        let read = tokio::task::spawn_blocking(move || {
            // Files of lists the user no longer has.
            for f in std::fs::read_dir(&from).into_iter().flatten().flatten().filter(|_| !only_reads) {
                let name = f.file_name().to_string_lossy().into_owned();
                if name.starts_with(OWN) && !of.iter().any(|k| name.starts_with(&k.file)) {
                    let _ = std::fs::remove_file(f.path());
                }
            }
            let mut all: Vec<Option<Arc<Compiled>>> = Vec::new();
            let next = std::sync::atomic::AtomicUsize::new(0);
            let made: Mutex<Vec<Option<Arc<Compiled>>>> = Mutex::new(vec![None; of.len()]);
            {
                let one = |k: &Kept| {
                    let made_from = (k.file.clone(), Some(checked(&from, k)?));
                    if let Some(c) = old.iter().find(|c| c.from == made_from) {
                        return Some(c.clone());
                    }
                    let p = path(&from, k);
                    let text = read_list(&p)?;
                    let built = match check(&text, 0, k.own) {
                        Ok(_) => build(k.title.as_str().into(), &text, made_from, false),
                        Err(why) => {
                            tracing::warn!(list = k.file, why, "a filter list on disk is damaged");
                            None
                        }
                    };
                    if built.is_none() && !only_reads {
                        // It is asked for again as if there were none.
                        let _ = std::fs::remove_file(p);
                    }
                    built.map(Arc::new)
                };
                let work = || {
                    loop {
                        let i = next.fetch_add(1, Ordering::Relaxed);
                        let Some(k) = of.get(i) else { return };
                        let c = one(k);
                        made.lock()[i] = c;
                    }
                };
                std::thread::scope(|s| {
                    for _ in 0..AT_ONCE.min(of.len()) {
                        s.spawn(work);
                    }
                });
            }
            all.append(&mut made.into_inner());
            if !lists.rules.is_empty() {
                let text = lists.rules.join("\n");
                let made_from = (text.clone(), None);
                all.push(match old.iter().find(|c| c.from == made_from) {
                    Some(c) => Some(c.clone()),
                    None => build(MY_RULES.into(), &text, made_from, true).map(Arc::new),
                });
            }
            all
        })
        .await;
        let Ok(built) = read else { return };
        let rules: Vec<Option<usize>> = built.iter().map(|c| c.as_ref().map(|c| c.rules)).collect();
        self.put(built.into_iter().flatten().collect());
        let mut s = self.0.status.lock();
        let was = std::mem::take(&mut s.lists);
        let all = kept.iter().zip(rules).map(|(k, rules)| {
            let name = k.name().to_string();
            let problem = was.iter().find(|l| l.name == name).and_then(|l| l.problem.clone());
            ListStatus { name, rules, problem }
        });
        s.lists = all.collect();
        s.sum_up(dir, &kept);
        tracing::info!(rules = s.rules, ms = t.elapsed().as_millis() as u64, "filter lists ready");
    }

    /// Whether a list couldn't be had the last time.
    fn failed(&self, k: &Kept) -> bool {
        self.0.status.lock().lists.iter().any(|l| l.name == k.name() && l.problem.is_some())
    }

    /// Whether a list is to be asked for now. One that failed waits until it is `late`.
    fn wants(&self, dir: &Path, k: &Kept, late: bool) -> bool {
        if self.failed(k) { late } else { due(dir, k).is_zero() }
    }

    /// How long there is nothing to do. What failed is asked for `again` then.
    fn rest(&self, dir: &Path, again: std::time::Instant) -> Duration {
        if !self.is_on() {
            // Turning it on says so.
            return SELDOM;
        }
        if self.0.status.lock().problem.is_some() {
            // The others may be due before.
            let left = again.saturating_duration_since(std::time::Instant::now());
            return left.min(self.due_in(dir)).max(Duration::from_secs(1));
        }
        // A computer that slept hours past the time hears of it soon.
        self.due_in(dir).clamp(Duration::from_secs(60), Duration::from_secs(3600))
    }

    /// How long until a list is to be asked for again, but for those that failed.
    fn due_in(&self, dir: &Path) -> Duration {
        let kept = self.0.lists.lock().kept();
        kept.iter().filter(|k| !self.failed(k)).map(|k| due(dir, k)).min().unwrap_or(SELDOM)
    }

    /// Gets these lists, and uses them.
    async fn update(&self, net: &NetClient, dir: &Path, wanted: &[Kept]) {
        let mut new = false;
        for k in wanted {
            let got = get(net, k, &path(dir, k)).await;
            if let Some(l) = self.0.status.lock().lists.iter_mut().find(|l| l.name == k.name()) {
                l.problem = got.as_ref().err().cloned();
            }
            new |= got.unwrap_or(false);
        }
        if new {
            self.reload(dir).await;
        } else {
            let kept = self.0.lists.lock().kept();
            self.0.status.lock().sum_up(dir, &kept);
        }
    }
}

/// What becomes of a request.
#[derive(Debug)]
pub(crate) enum Verdict {
    Passes,
    Blocked(BlockedBy),
    /// It is made with this address instead: the same without some of its parameters.
    Without(Url),
}

/// The address without the parameters that lists take out (`removeparam`), if they do.
fn without_params(engines: &[Arc<Compiled>], url: &Url, document: &str, kind: &str, method: &str) -> Option<Verdict> {
    let mut now = url.clone();
    for c in engines {
        let r = AdRequest::new(now.as_str(), document, kind, method).ok()?;
        let Some(to) = c.engine.check_network_request_subset(&r, false, false).rewritten_url else { continue };
        let Ok(to) = Url::parse(&to) else { continue };
        // Nothing but the query may differ, whatever was made of it.
        let same = |u: &Url| (u.origin(), u.path().to_string(), u.fragment().map(str::to_string));
        if same(&to) == same(url) && to.query().is_none_or(|q| q.len() < now.query().map_or(0, str::len)) {
            now = to;
        }
    }
    (now != *url).then_some(Verdict::Without(now))
}

/// The list that blocks a request. An exception in any of them lets it pass, but for rules
/// that are marked as important.
fn matching(engines: &[Arc<Compiled>], r: &AdRequest) -> Option<BlockedBy> {
    let mut by = None;
    for (i, c) in engines.iter().enumerate() {
        let m = c.engine.check_network_request_subset(r, by.is_some(), false);
        if m.important || by.is_none() && m.filter.is_some() {
            let rule = m.filter.as_ref().and_then(|f| f.raw_line.clone()).filter(|_| c.from.1.is_none());
            let found = BlockedBy { list: c.title.clone(), rule: rule.map(|r| r.to_string()) };
            if m.important {
                return Some(found);
            }
            by = Some((i, found));
        }
        if m.exception.is_some() {
            // (An important rule of a later list would still count.)
            let rest = &engines[i + 1..];
            return rest.iter().find_map(|c| {
                let m = c.engine.check_network_request_subset(r, true, false);
                m.important.then(|| BlockedBy { list: c.title.clone(), rule: None })
            });
        }
    }
    let (i, found) = by?;
    let excepted = engines[..i].iter().any(|c| c.engine.check_network_request_subset(r, true, false).exception.is_some());
    (!excepted).then_some(found)
}

/// How long until a list is to be asked for again.
fn due(dir: &Path, k: &Kept) -> Duration {
    let age = checked(dir, k).map(|t| t.elapsed().unwrap_or(Duration::MAX));
    age.map_or(Duration::ZERO, |age| expires(&path(dir, k)).saturating_sub(age))
}

fn path(dir: &Path, s: &Kept) -> PathBuf {
    dir.join(format!("{}.txt", s.file))
}

/// When a list was last known to be current: its file's time.
fn checked(dir: &Path, s: &Kept) -> Option<SystemTime> {
    std::fs::metadata(path(dir, s)).ok()?.modified().ok()
}

fn read_list(p: &Path) -> Option<String> {
    if std::fs::metadata(p).ok()?.len() > MAX_LIST as u64 {
        return Some(String::new());
    }
    Some(String::from_utf8_lossy(&std::fs::read(p).ok()?).into_owned())
}

/// How long the list says it is good for.
fn expires(p: &Path) -> Duration {
    use std::io::Read;
    let mut head = Vec::new();
    let _ = std::fs::File::open(p).map(|f| f.take(4096).read_to_end(&mut head));
    let says = match read_list_metadata(&String::from_utf8_lossy(&head)).expires {
        Some(ExpiresInterval::Hours(h)) => Duration::from_secs(u64::from(h) * 3600),
        Some(ExpiresInterval::Days(d)) => Duration::from_secs(u64::from(d) * 86400),
        None => USUALLY,
    };
    says.clamp(OFTEN, SELDOM)
}

/// Whether `text` is a filter list, and how many rules it has. `before`: how many it had.
/// `own`: one the user chose, which may be short and may not say what it is.
fn check(text: &str, before: usize, own: bool) -> Result<usize, String> {
    if text.len() > MAX_LIST {
        return Err("it is too large".into());
    }
    let head = text.trim_start_matches('\u{feff}').lines().next().unwrap_or_default();
    if !head.starts_with("[Adblock") && (!own || head.trim_start().starts_with(['<', '{']) || text.contains('\0')) {
        return Err("it isn't a filter list".into());
    }
    let rules = count(text);
    if rules < if own { 1 } else { MIN_RULES } || !own && rules < before / 2 {
        return Err(format!("it has only {rules} rules"));
    }
    Ok(rules)
}

fn count(text: &str) -> usize {
    text.lines().filter(|l| !l.trim().is_empty() && !l.starts_with(['!', '['])).count()
}

/// Compiles a list, which takes a moment. `None` if it can't be done. `keep`: with its
/// rules as they are written.
fn build(title: Arc<str>, text: &str, from: (String, Option<SystemTime>), keep: bool) -> Option<Compiled> {
    std::panic::catch_unwind(|| {
        let mut set = FilterSet::new(keep);
        set.add_filter_list(text.to_string(), ParseOptions::default());
        let engine = Engine::new_with_filter_set(set);
        let everywhere = engine.url_cosmetic_resources("https://nowhere.invalid/").hide_selectors;
        Compiled { title, engine, rules: count(text), from, everywhere }
    })
    .ok()
}

/// Gets one list. True if it differs from the copy there was, which it replaces.
async fn get(net: &NetClient, s: &Kept, to: &Path) -> Result<bool, String> {
    let url = Url::parse(&s.url).map_err(|e| e.to_string())?;
    // It says nothing about the user, and takes nothing from the answer but the list.
    // The cache may know that the list is still the same, but not decide that by itself.
    let headers = vec![("cache-control".into(), "no-cache".into())];
    let req = Request { credentials: false, destination: Destination::Fetch, headers, ..Request::document(url) };
    let r = net.with_timeout(GET_WAIT).always_secure().fetch(req, &|_, _| {}).await.map_err(|e| e.to_string())?;
    if !r.status.is_success() || r.url.scheme() != "https" {
        return Err(format!("the server answered with {}", r.status.as_u16()));
    }
    let (own, to) = (s.own, to.to_path_buf());
    tokio::task::spawn_blocking(move || {
        let text = std::str::from_utf8(&r.body).map_err(|_| "it isn't text".to_string());
        save(&to, text?, own)
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Puts a list that is in order in the place of the last one. True if it is another.
fn save(to: &Path, text: &str, own: bool) -> Result<bool, String> {
    let old = read_list(to).unwrap_or_default();
    check(text, check(&old, 0, own).unwrap_or(0), own)?;
    // One that can't be compiled mustn't replace one that can.
    if text != old && build("".into(), text, (String::new(), None), false).is_none() {
        return Err("it can't be used".into());
    }
    let io = |e: std::io::Error| format!("it can't be saved ({e})");
    if let Some(dir) = to.parent() {
        std::fs::create_dir_all(dir).map_err(io)?;
    }
    // Another window of the same profile may do the same just now.
    let new = to.with_extension(format!("{}.new", std::process::id()));
    std::fs::write(&new, text).and_then(|()| std::fs::rename(&new, to)).map_err(|e| {
        let _ = std::fs::remove_file(&new);
        io(e)
    })?;
    Ok(text != old)
}

/// The kind of request, as lists call them (`None`: never blocked).
fn kind(d: Destination) -> Option<&'static str> {
    Some(match d {
        // Only frames' come here: see `NetClient`.
        Destination::Document => "sub_frame",
        Destination::Style => "stylesheet",
        Destination::Font => "font",
        Destination::Image => "image",
        Destination::Script => "script",
        Destination::Media => "media",
        Destination::Fetch => "xmlhttprequest",
        Destination::Socket => "websocket",
        Destination::Download => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn url(s: &str) -> Url {
        Url::parse(s).unwrap()
    }

    async fn blocked(f: &Filters, u: &str, d: Destination, top: &str) -> bool {
        f.blocks(&url(u), d, &url(top), &url(top), "GET").await.is_some()
    }

    #[tokio::test]
    async fn rules_say_what_is_blocked_and_where() {
        let f = Filters::of_rules(
            "||ads.example^\n/banner/*$image\n@@||ads.example/needed.js$domain=shop.example\n||track.example^$third-party\n||sock.example^$websocket\n||frame.example^$subdocument\n",
        );
        let page = "https://news.example/";
        for (u, d) in [
            ("https://ads.example/a.js", Destination::Script),
            ("https://cdn.ads.example/x", Destination::Fetch),
            ("https://news.example/banner/1.png", Destination::Image),
            ("https://track.example/t", Destination::Fetch),
            ("wss://sock.example/", Destination::Socket),
            ("https://frame.example/", Destination::Document),
        ] {
            assert!(blocked(&f, u, d, page).await, "{u}");
        }
        for (u, d, top) in [
            ("https://news.example/banner/1.js", Destination::Script, page),
            ("https://ads.example/needed.js", Destination::Script, "https://shop.example/"),
            ("https://track.example/t", Destination::Fetch, "https://www.track.example/"),
            ("https://frame.example/", Destination::Image, page),
            ("https://ads.example/file.zip", Destination::Download, page),
        ] {
            assert!(!blocked(&f, u, d, top).await, "{u}");
        }
    }

    /// A frame's own files are its own, whatever page it is in; turning the blocker off for
    /// the page covers its frames.
    #[tokio::test]
    async fn rules_go_by_the_document_that_asks() {
        let f = Filters::of_rules("||player.example^$third-party\n||ads.example^\n@@||ads.example^$domain=player.example\n");
        let (page, frame) = (url("https://news.example/"), url("https://embed.player.example/"));
        let ask = async |u: &str, by: &Url| f.blocks(&url(u), Destination::Script, &page, by, "GET").await.is_some();
        assert!(!ask("https://cdn.player.example/v.js", &frame).await && ask("https://cdn.player.example/v.js", &page).await);
        assert!(!ask("https://ads.example/a.js", &frame).await && ask("https://ads.example/a.js", &page).await);
        f.set_on_for(&page, false);
        assert!(!ask("https://ads.example/a.js", &url("https://other.example/")).await);
    }

    #[tokio::test]
    async fn sites_can_be_left_alone() {
        let f = Filters::of_rules("||ads.example^\nnews.example##.promo\n");
        let (page, ad) = (url("https://www.news.example/a"), "https://ads.example/a.js");
        f.set_on_for(&page, false);
        assert_eq!(f.off_sites(), ["news.example"]);
        assert!(!blocked(&f, ad, Destination::Script, "https://m.news.example/").await, "all of the site");
        assert!(blocked(&f, ad, Destination::Script, "https://other.example/").await);
        assert!(f.hide(&page, &page).await.is_none());
        f.set_on_for(&page, true);
        assert!(blocked(&f, ad, Destination::Script, page.as_str()).await);
        assert_eq!(f.hide(&page, &page).await.unwrap().selectors, [".promo"]);
        f.set_on(false);
        assert!(!blocked(&f, ad, Destination::Script, page.as_str()).await);
    }

    #[tokio::test]
    async fn elements_are_named_as_they_come() {
        let f = Filters::of_rules(
            "##.ad-box\n##.ad-box > .inner\n###sponsor\nquiet.example#@#.ad-box\n@@||plain.example^$generichide\nplain.example##.own\n",
        );
        let h = async |u: &str| f.hide(&url(u), &url(u)).await.unwrap();
        let all = h("https://a.example/").await;
        assert!(all.selectors.is_empty());
        let mut got = f.hide_more(&all, ["x", "ad-box"], ["sponsor"]);
        got.sort();
        assert_eq!(got, ["#sponsor", ".ad-box", ".ad-box > .inner"]);
        assert!(!f.hide_more(&h("https://quiet.example/").await, ["ad-box"], []).contains(&".ad-box".to_string()));
        let plain = h("https://plain.example/").await;
        assert_eq!((plain.selectors.as_slice(), f.hide_more(&plain, ["ad-box"], []).len()), (&[".own".to_string()][..], 0));
    }

    /// While it is off nothing is asked for, so there is nothing to wake up for either.
    #[test]
    fn it_rests_while_it_is_off() {
        let f = Filters::of_rules("||ads.example^\n");
        let (dir, past) = (std::env::temp_dir(), std::time::Instant::now());
        f.0.status.lock().problem = Some("no server".into());
        assert_eq!(f.rest(&dir, past), Duration::from_secs(1));
        f.set_on(false);
        assert_eq!(f.rest(&dir, past), SELDOM);
        f.0.status.lock().problem = None;
        assert_eq!(f.rest(&dir, past), SELDOM);
    }

    /// Lists and rules can be changed while pages load; each says what it blocked.
    #[tokio::test]
    async fn the_user_chooses_lists_and_writes_rules() {
        let dir = std::env::temp_dir().join(format!("oxide-own-lists-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let own = "https://lists.example/mine.txt".to_string();
        let lists = Lists {
            known: vec!["easylist".into(), "nonsense".into()],
            own: vec![own.clone(), own.clone()],
            rules: vec!["||mine.example^".into(), "@@||ads7.example^".into(), "##.own".into(), "||ads8.example^$important".into()],
        };
        let kept = lists.kept();
        assert_eq!(kept.len(), 2);
        save(&path(&dir, &kept[0]), &list(2000, "##a[target=ad]\n"), false).unwrap();
        for bad in ["<html>", "", "{}"] {
            assert!(save(&path(&dir, &kept[1]), bad, true).is_err());
        }
        save(&path(&dir, &kept[1]), "! Title: short\n||short.example^\n@@||ads8.example^\n@@||quiet.example^$generichide\n", true).unwrap();
        std::fs::write(dir.join("own-0123.txt"), "||old^").unwrap();
        let f = Filters::new(dir.clone());
        f.set_lists(lists);
        assert!(f.0.changed.load(Ordering::Relaxed) && *f.0.reading.subscribe().borrow());
        f.reload(&dir).await;
        f.0.reading.send_replace(false);
        assert!(!dir.join("own-0123.txt").exists());
        let page = url("https://news.example/");
        let by = async |u: &str| f.blocks(&url(u), Destination::Script, &page, &page, "GET").await.map(|b| (b.list.to_string(), b.rule));
        assert_eq!(by("https://ads9.example/").await, Some(("EasyList".into(), None)));
        assert_eq!(by("https://short.example/").await, Some(("mine.txt (lists.example)".into(), None)));
        assert_eq!(by("https://mine.example/").await, Some((MY_RULES.into(), Some("||mine.example^".into()))));
        assert_eq!(by("https://ads7.example/").await, None, "one list's exception counts for all");
        assert_eq!(by("https://ads8.example/").await.unwrap().0, MY_RULES, "but not against what is important");
        let hidden = |h: Hide| {
            let mut v = h.selectors;
            v.sort();
            (v, h.only_named)
        };
        let quiet = url("https://quiet.example/");
        assert_eq!(hidden(f.hide(&page, &page).await.unwrap()).0, ["a[target=ad]"]);
        assert_eq!(hidden(f.hide(&quiet, &quiet).await.unwrap()), (vec![], true));
        let all = f.hide(&page, &page).await.unwrap();
        assert_eq!(f.hide_more(&all, ["own"], []), [".own"]);
        // Another rule: the lists aren't compiled again.
        let before = f.0.engines.read().clone();
        let now = f.0.lists.lock().clone();
        f.set_lists(Lists { rules: vec!["||other.example^".into()], ..now });
        f.reload(&dir).await;
        let after = f.0.engines.read().clone();
        assert!(Arc::ptr_eq(&before[0], &after[0]) && Arc::ptr_eq(&before[1], &after[1]) && !Arc::ptr_eq(&before[2], &after[2]));
        assert_eq!(f.status().lists.iter().map(|l| l.rules).collect::<Vec<_>>(), [Some(2001), Some(3)]);
        f.set_lists(Lists { known: vec![], own: vec![], rules: vec![] });
        f.reload(&dir).await;
        assert!(f.0.engines.read().is_empty() && f.due_in(&dir) == SELDOM);
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn list(n: usize, extra: &str) -> String {
        let mut s = String::from("[Adblock Plus 2.0]\n! Expires: 2 days (update frequency)\n");
        (0..n).for_each(|i| s += &format!("||ads{i}.example^\n"));
        s + extra
    }

    #[tokio::test]
    async fn only_good_lists_replace_good_ones() {
        let dir = std::env::temp_dir().join(format!("oxide-filters-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let to = path(&dir, &Lists::default().kept()[0]);
        assert_eq!(save(&to, &list(3000, ""), false), Ok(true));
        assert_eq!(save(&to, &list(3000, ""), false), Ok(false), "the same");
        for bad in ["", "<!doctype html><title>Sign in</title>", &list(10, ""), &list(1200, "")] {
            assert!(save(&to, bad, false).is_err());
        }
        assert_eq!(save(&to, &list(3100, ""), false), Ok(true));
        assert_eq!(expires(&to), Duration::from_secs(2 * 86400));

        // A browser that starts has them before its first request; nothing asks the network.
        let f = Filters::new(dir.clone());
        let due = f.due_in(&dir);
        assert!(due.is_zero(), "there is another list to get");
        let (g, d) = (f.clone(), dir.clone());
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(50)).await;
            g.reload(&d).await;
            g.0.reading.send_replace(false);
        });
        assert!(blocked(&f, "https://ads3099.example/x", Destination::Script, "https://a.example/").await);
        assert_eq!(f.status().rules, 3100);

        // A damaged copy isn't used, nor kept.
        std::fs::write(&to, "[Adblock Plus 2.0]\n||x^\n").unwrap();
        // (A private window leaves everything as it is, also what it has no use for.)
        let own = dir.join("own-0123.txt");
        std::fs::write(&own, "||old^").unwrap();
        let f = Filters::reader(dir.clone());
        f.reload(&dir).await;
        assert!(f.0.engines.read().is_empty() && to.exists() && own.exists());
        let f = Filters::new(dir.clone());
        f.reload(&dir).await;
        assert!(f.0.engines.read().is_empty() && !to.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Answers every request with a redirect to `/ads/x`, and tells how many came.
    async fn redirecting() -> (String, Arc<std::sync::atomic::AtomicUsize>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let at = format!("127.0.0.1:{}", l.local_addr().unwrap().port());
        let hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let n = hits.clone();
        tokio::spawn(async move {
            while let Ok((mut c, _)) = l.accept().await {
                n.fetch_add(1, Ordering::SeqCst);
                let _ = c.read(&mut [0; 4096]).await;
                let _ = c.write_all(b"HTTP/1.1 302 Found\r\nLocation: /ads/x\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await;
            }
        });
        (at, hits)
    }

    #[tokio::test]
    async fn every_kind_of_request_passes_redirects_and_sockets_too() {
        use crate::{Asker, HttpsMode, NetError};
        let (at, hits) = redirecting().await;
        let records = Arc::new(Mutex::new(Vec::new()));
        let seen = records.clone();
        let net = NetClient::new(HttpsMode::Permissive)
            .with_filters(Filters::of_rules("/ads/*\n"))
            .with_observer(Arc::new(move |r| seen.lock().push(r.blocked.is_some())));
        let page = Asker::page(&url("http://page.example/"));
        let to = |p: &str| url(&format!("http://{at}{p}"));
        let kinds = [
            Destination::Document,
            Destination::Style,
            Destination::Font,
            Destination::Image,
            Destination::Script,
            Destination::Media,
            Destination::Fetch,
        ];
        for d in kinds {
            let before = hits.load(Ordering::SeqCst);
            for (path, asked) in [("/ads/1", 0), ("/fine", 1)] {
                let r = net.fetch(Request::subresource(to(path), d, &page), &|_, _| {}).await;
                assert!(matches!(r, Err(NetError::Blocked)), "{d:?} {path}");
                assert_eq!(hits.load(Ordering::SeqCst), before + asked, "{d:?} {path}: nobody is asked for what is blocked");
            }
        }
        let n = hits.load(Ordering::SeqCst);
        let ws = net.websocket(&url(&format!("ws://{at}/ads/s")), &[], "http://page.example", &page).await;
        assert!(matches!(ws, Err(NetError::Blocked)));
        assert_eq!(hits.load(Ordering::SeqCst), n);
        assert_eq!(records.lock().iter().filter(|b| **b).count(), 2 * kinds.len() + 1);
        // The page of a tab is the user's choice.
        let own = net.fetch(Request::document(to("/ads/1")), &|_, _| {}).await;
        assert!(!matches!(own, Err(NetError::Blocked)));
    }

    /// One list that fails isn't a reason to get the others again, nor is every edit one to
    /// ask for it.
    #[tokio::test]
    async fn only_what_failed_is_asked_for_again() {
        let dir = std::env::temp_dir().join(format!("oxide-lists-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let f = Filters::new(dir.clone());
        let own: Vec<String> = (0..100).map(|i| format!("https://lists.example/{i}.txt")).collect();
        f.set_lists(Lists { known: Vec::new(), own, rules: vec!["||mine.example^".into()] });
        let kept = f.0.lists.lock().kept();
        assert_eq!(kept.len(), MOST_OWN);
        for (i, k) in kept.iter().enumerate().skip(1) {
            std::fs::write(path(&dir, k), format!("||ads{i}.example^\n")).unwrap();
        }
        f.reload(&dir).await;
        let s = f.status();
        assert_eq!((s.lists.len(), s.lists[0].rules, s.lists[5].rules, s.rules), (MOST_OWN, None, Some(1), MOST_OWN));
        assert_eq!(&*f.0.engines.read()[4].title, kept[5].title, "in their order");
        let wanted = |late| kept.iter().filter(|k| f.wants(&dir, k, late)).count();
        assert_eq!((wanted(false), f.due_in(&dir)), (1, Duration::ZERO), "the one that isn't here");
        f.0.status.lock().lists[0].problem = Some("no".into());
        f.reload(&dir).await;
        assert!(f.status().problem.is_some_and(|p| p.contains("0.txt")));
        assert_eq!((wanted(false), wanted(true)), (0, 1), "it waits, and the others aren't due");
        assert!(f.due_in(&dir) > Duration::from_secs(3600));
        f.set_lists(Lists { known: Vec::new(), own: vec![kept[1].url.clone()], rules: Vec::new() });
        f.reload(&dir).await;
        assert_eq!(f.status().problem, None, "of a list that is gone");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn parameters_are_taken_out() {
        let f = Filters::of_rules("$removeparam=utm_source\n$removeparam=fbclid\n||shop.example^$removeparam=ref\n||ads.example^\n");
        let page = url("https://news.example/");
        let now = async |u: &str, top: bool, method: &str| {
            let by = (!top).then_some((&page, &page));
            match f.judge(&url(u), if top { Destination::Document } else { Destination::Fetch }, by, method).await {
                Verdict::Without(u) => u.to_string(),
                Verdict::Passes => "same".into(),
                Verdict::Blocked(_) => "blocked".into(),
            }
        };
        for top in [true, false] {
            assert_eq!(now("https://shop.example/a?utm_source=x&b=1&ref=2&fbclid=3#h", top, "GET").await, "https://shop.example/a?b=1#h");
            assert_eq!(now("https://other.example/?ref=2", top, "GET").await, "same");
            assert_eq!(now("https://other.example/?fbclid=2", top, "GET").await, "https://other.example/");
            assert_eq!(now("https://other.example/?fbclid=2", top, "POST").await, "same");
            assert_eq!(now("https://other.example/", top, "GET").await, "same");
        }
        assert_eq!(now("https://ads.example/?fbclid=1", false, "GET").await, "blocked");
        assert_eq!(now("https://ads.example/?a=1", true, "GET").await, "same", "a page of a tab is never blocked");
        f.set_on_for(&url("https://other.example/"), false);
        assert_eq!(now("https://other.example/?fbclid=2", true, "GET").await, "same");
    }

    /// Rules nobody would write are read, or not, and do no harm.
    #[tokio::test]
    async fn hostile_rules_do_no_harm() {
        let mut rules = String::new();
        for r in [
            "/(a+)+$/",
            "/(((((((((((a{99}){99}){99}){99}/",
            "||",
            "@@",
            "##",
            "#@#",
            "###",
            "*",
            "$",
            "||*^*^*^",
            "|||",
            "/[/",
            "$domain=",
            "a$domain=~|~|,,,",
            "##+js(x, y)",
            "##:has(:has(:has(a)))",
            "##a{}*{color:red}",
            "\u{202e}\u{0}",
            "||\u{e9}\u{e9}\u{e9}^$third-party,~third-party",
            "a$redirect=x",
            "a$removeparam=/x/",
            "a$csp=script-src 'none'",
        ] {
            rules += r;
            rules.push('\n');
        }
        rules += &"x".repeat(1 << 20);
        rules += "\n||ads.example^\n";
        let f = Filters::of_rules(&rules);
        let t = std::time::Instant::now();
        let long = format!("https://site.example/{}", "a".repeat(60_000));
        for u in ["https://ads.example/", "https://site.example/?a=1", long.as_str()] {
            let _ = blocked(&f, u, Destination::Script, "https://page.example/").await;
        }
        assert!(t.elapsed() < Duration::from_secs(5), "{:?}", t.elapsed());
        let _ = f.hide(&url("https://page.example/"), &url("https://page.example/")).await;
    }
}
