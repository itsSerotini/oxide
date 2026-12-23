//! The ad blocker: which requests are not made, by filter lists in the format of
//! Adblock Plus (EasyList and others), matched by Brave's `adblock`.
//!
//! - **Lists are data from the internet.** One is used only if it reads like a list of a
//!   sensible size ([`check`]), and takes the place of the last good copy only then. A list
//!   can keep requests from being made and elements from being shown, and no more: what else
//!   the format has (scripts to inject, requests to rewrite) is left out.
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

use adblock::lists::{ExpiresInterval, FilterSet, ParseOptions, read_list_metadata};
use adblock::{Engine, request::Request as AdRequest};
use parking_lot::{Mutex, RwLock};
use url::Url;

use crate::client::{Destination, NetClient, Request};
use crate::cookies::site_of;

/// A list and where it is kept up to date.
struct Source {
    /// Its file's name, without the ending.
    file: &'static str,
    url: &'static str,
}

/// Both by the EasyList authors (<https://easylist.to/>), under GPL 3 or CC BY-SA 3.0. Oxide
/// doesn't contain them; it gets them for the user.
const SOURCES: [Source; 2] = [
    Source { file: "easylist", url: "https://easylist.to/easylist/easylist.txt" },
    Source { file: "easyprivacy", url: "https://easylist.to/easylist/easyprivacy.txt" },
];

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
}

/// What to hide on a page.
#[derive(Debug, Default)]
pub struct Hide {
    pub selectors: Vec<String>,
    /// Selectors that must not be hidden there.
    exceptions: HashSet<String>,
    /// The lists hide nothing there but what they name for that site.
    pub only_named: bool,
}

#[derive(Clone)]
pub struct Filters(Arc<Shared>);

struct Shared {
    dir: Option<PathBuf>,
    engine: RwLock<Option<Arc<Engine>>>,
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
        let some = SOURCES.iter().any(|s| path(&dir, s).exists());
        Self::with(Some(dir), some)
    }

    /// With these rules, for good.
    pub fn of_rules(rules: &str) -> Self {
        let me = Self::with(None, false);
        me.put(build(&[rules.to_string()]).unwrap_or_default());
        me
    }

    fn with(dir: Option<PathBuf>, reading: bool) -> Self {
        Self(Arc::new(Shared {
            dir,
            engine: RwLock::default(),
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
            let mut wait = Duration::ZERO;
            loop {
                tokio::select! {
                    () = me.0.now.notified() => {}
                    () = tokio::time::sleep(wait) => {}
                }
                let failed = me.0.status.lock().problem.is_some();
                let asked = me.0.asked.swap(false, Ordering::Relaxed);
                // While it is off, nothing is asked of anyone.
                if asked || (me.is_on() && (failed || me.due_in(&dir).is_zero())) {
                    me.0.status.lock().updating = true;
                    changed();
                    let result = me.update(&net, &dir, asked || failed).await;
                    let mut s = me.0.status.lock();
                    s.problem = result.err();
                    if let Some(p) = &s.problem {
                        tracing::warn!(problem = %p, "the filter lists couldn't be updated");
                    }
                }
                me.0.status.lock().updating = false;
                changed();
                wait = if me.0.status.lock().problem.is_some() {
                    retry = (retry * 2).min(RETRY_MOST);
                    retry / 2
                } else {
                    retry = RETRY;
                    // A computer that slept hours past the time hears of it soon.
                    me.due_in(&dir).clamp(Duration::from_secs(60), Duration::from_secs(3600))
                };
            }
        });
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
    async fn engine(&self) -> Option<Arc<Engine>> {
        let mut reading = self.0.reading.subscribe();
        if *reading.borrow() {
            let _ = tokio::time::timeout(START_WAIT, reading.wait_for(|r| !r)).await;
        }
        self.0.engine.read().clone()
    }

    /// Whether a request of a page isn't to be made. `top`: the page the user is on, whose
    /// site may be left alone. `document`: what asks, which rules go by.
    pub(crate) async fn blocks(&self, url: &Url, destination: Destination, top: &Url, document: &Url, method: &str) -> bool {
        let Some(kind) = kind(destination) else { return false };
        if !self.is_on_for(top) {
            return false;
        }
        let Some(engine) = self.engine().await else { return false };
        // Rules look at the start of an address; a page may make it megabytes long.
        let address = &url.as_str()[..url.as_str().len().min(MAX_ADDRESS)];
        // Lists and addresses are both from strangers: a fault in matching blocks nothing.
        let matched = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            AdRequest::new(address, document.as_str(), kind, method).is_ok_and(|r| engine.check_network_request(&r).should_block())
        }));
        matched.unwrap_or_else(|_| {
            tracing::warn!(%url, "the ad blocker failed");
            false
        })
    }

    /// What to hide in a document, whatever is in it. `None` if nothing is.
    pub async fn hide(&self, document: &Url, top: &Url) -> Option<Hide> {
        if !self.is_on_for(top) || !matches!(document.scheme(), "http" | "https") {
            return None;
        }
        let engine = self.engine().await?;
        let document = document.to_string();
        // Off the threads that serve the network. A panic there only fails the task.
        let find = move || {
            let r = engine.url_cosmetic_resources(&document);
            Hide { selectors: r.hide_selectors.into_iter().collect(), exceptions: r.exceptions, only_named: r.generichide }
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
        let Some(engine) = self.0.engine.read().clone() else { return Vec::new() };
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| engine.hidden_class_id_selectors(classes, ids, &hide.exceptions)))
            .unwrap_or_default()
    }

    fn put(&self, (engine, rules): (Option<Engine>, usize)) {
        *self.0.engine.write() = engine.map(Arc::new);
        self.0.status.lock().rules = rules;
    }

    /// Uses the lists on disk.
    async fn reload(&self, dir: &Path) {
        let t = std::time::Instant::now();
        let from = dir.to_path_buf();
        let read = tokio::task::spawn_blocking(move || {
            let lists: Vec<String> = SOURCES
                .iter()
                .filter_map(|s| {
                    let p = path(&from, s);
                    let text = read_list(&p)?;
                    match check(&text, 0) {
                        Ok(_) => Some(text),
                        Err(why) => {
                            // It is asked for again as if there were none.
                            tracing::warn!(list = s.file, why, "a filter list on disk is damaged");
                            let _ = std::fs::remove_file(p);
                            None
                        }
                    }
                })
                .collect();
            if lists.is_empty() { None } else { build(&lists) }
        })
        .await;
        if let Ok(Some(built)) = read {
            self.put(built);
            let mut s = self.0.status.lock();
            s.updated = SOURCES.iter().map(|l| checked(dir, l)).min().flatten();
            tracing::info!(rules = s.rules, ms = t.elapsed().as_millis() as u64, "filter lists ready");
        }
    }

    /// How long until a list is to be asked for again.
    fn due_in(&self, dir: &Path) -> Duration {
        let of = |s: &Source| {
            let age = checked(dir, s)?.elapsed().unwrap_or(Duration::MAX);
            Some(expires(&path(dir, s)).saturating_sub(age))
        };
        SOURCES.iter().map(|s| of(s).unwrap_or_default()).min().unwrap_or_default()
    }

    /// Gets the lists that are due (`all`: every one), and uses them.
    async fn update(&self, net: &NetClient, dir: &Path, all: bool) -> Result<(), String> {
        let mut problem = Ok(());
        let mut new = false;
        for s in &SOURCES {
            let p = path(dir, s);
            let due = checked(dir, s).is_none_or(|t| t.elapsed().unwrap_or(Duration::MAX) >= expires(&p));
            if !due && !all {
                continue;
            }
            match get(net, s, &p).await {
                Ok(changed) => new |= changed,
                Err(why) => problem = Err(why),
            }
        }
        if new {
            self.reload(dir).await;
        } else {
            self.0.status.lock().updated = SOURCES.iter().map(|l| checked(dir, l)).min().flatten();
        }
        problem
    }
}

fn path(dir: &Path, s: &Source) -> PathBuf {
    dir.join(format!("{}.txt", s.file))
}

/// When a list was last known to be current: its file's time.
fn checked(dir: &Path, s: &Source) -> Option<SystemTime> {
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
fn check(text: &str, before: usize) -> Result<usize, String> {
    if text.len() > MAX_LIST {
        return Err("it is too large".into());
    }
    let head = text.trim_start_matches('\u{feff}').lines().next().unwrap_or_default();
    if !head.starts_with("[Adblock") {
        return Err("it isn't a filter list".into());
    }
    let rules = text.lines().skip(1).filter(|l| !l.trim().is_empty() && !l.starts_with('!')).count();
    if rules < MIN_RULES || rules < before / 2 {
        return Err(format!("it has only {rules} rules"));
    }
    Ok(rules)
}

/// Compiles lists, which takes a moment. `None` if it can't be done.
fn build(lists: &[String]) -> Option<(Option<Engine>, usize)> {
    let rules = lists.iter().flat_map(|l| l.lines()).filter(|l| !l.is_empty() && !l.starts_with(['!', '['])).count();
    std::panic::catch_unwind(|| {
        let mut set = FilterSet::new(false);
        for l in lists {
            set.add_filter_list(l.clone(), ParseOptions::default());
        }
        (Some(Engine::new_with_filter_set(set)), rules)
    })
    .ok()
}

/// Gets one list. True if it differs from the copy there was, which it replaces.
async fn get(net: &NetClient, s: &Source, to: &Path) -> Result<bool, String> {
    let url = Url::parse(s.url).map_err(|e| e.to_string())?;
    // It says nothing about the user, and takes nothing from the answer but the list.
    // The cache may know that the list is still the same, but not decide that by itself.
    let headers = vec![("cache-control".into(), "no-cache".into())];
    let req = Request { credentials: false, destination: Destination::Fetch, headers, ..Request::document(url) };
    let r = net.with_timeout(GET_WAIT).fetch(req, &|_, _| {}).await.map_err(|e| format!("{}: {e}", s.file))?;
    if !r.status.is_success() || r.url.scheme() != "https" {
        return Err(format!("{}: the server answered with {}", s.file, r.status.as_u16()));
    }
    let (name, to) = (s.file, to.to_path_buf());
    tokio::task::spawn_blocking(move || {
        let text = std::str::from_utf8(&r.body).map_err(|_| "it isn't text".to_string());
        save(&to, text?)
    })
    .await
    .map_err(|e| e.to_string())?
    .map_err(|e| format!("{name}: {e}"))
}

/// Puts a list that is in order in the place of the last one. True if it is another.
fn save(to: &Path, text: &str) -> Result<bool, String> {
    let old = read_list(to).unwrap_or_default();
    check(text, check(&old, 0).unwrap_or(0))?;
    // One that can't be compiled mustn't replace one that can.
    if text != old && build(&[text.to_string()]).is_none() {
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
        f.blocks(&url(u), d, &url(top), &url(top), "GET").await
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
        let ask = async |u: &str, by: &Url| f.blocks(&url(u), Destination::Script, &page, by, "GET").await;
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

    fn list(n: usize, extra: &str) -> String {
        let mut s = String::from("[Adblock Plus 2.0]\n! Expires: 2 days (update frequency)\n");
        (0..n).for_each(|i| s += &format!("||ads{i}.example^\n"));
        s + extra
    }

    #[tokio::test]
    async fn only_good_lists_replace_good_ones() {
        let dir = std::env::temp_dir().join(format!("oxide-filters-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let to = path(&dir, &SOURCES[0]);
        assert_eq!(save(&to, &list(3000, "")), Ok(true));
        assert_eq!(save(&to, &list(3000, "")), Ok(false), "the same");
        for bad in ["", "<!doctype html><title>Sign in</title>", &list(10, ""), &list(1200, "")] {
            assert!(save(&to, bad).is_err());
        }
        assert_eq!(save(&to, &list(3100, "")), Ok(true));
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
        let f = Filters::new(dir.clone());
        f.reload(&dir).await;
        assert!(f.0.engine.read().is_none() && !to.exists());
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
            .with_observer(Arc::new(move |r| seen.lock().push(r.blocked)));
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
