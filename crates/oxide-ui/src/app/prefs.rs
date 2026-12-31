//! Where the user's settings meet the rest of the browser: they are read from the profile,
//! told to the network, the pages and the downloads as they change, and written back. Other
//! windows with the same profile hear of it, and this one hears of theirs.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender};
use std::time::{Duration, Instant};

use oxide_core::TabId;
use oxide_core::downloads::DownloadId;
use oxide_core::profile::{News, Profile};
use oxide_css::media::MediaContext;
use oxide_net::filter::Lists;
use oxide_net::{Autoplay, CookiePolicy, HttpsMode, Permit, Policy, SitePolicy};
use winit::event_loop::EventLoopProxy;

use crate::clear_data::ClearData;
use crate::library::bookmarks::FileAction;
use crate::popups::PopupAction;
use crate::settings::{Change, Settings, file, look};
use crate::settings_page::{SettingsAction, What};
use crate::shield::ShieldAction;
use crate::tokens::ThemeMode;

use super::{Action, ActiveEventLoop, Command, Wake, WindowState};

/// Changes are written together: a slider makes many.
const STORE_EVERY: Duration = Duration::from_millis(250);
const RETRY_EVERY: Duration = Duration::from_secs(5);

/// What came of something that would have kept the window waiting.
pub(super) enum Done {
    Nothing,
    Folder(PathBuf),
    Read(What, Result<String, String>),
    Wrote(What, Result<PathBuf, String>),
    /// Where a file goes. Without a path the user changed their mind.
    Place(DownloadId, Option<PathBuf>),
    /// Files for an `<input type=file>` of a page: the tab, its navigation, and the element.
    Files((TabId, u64, oxide_html::NodeId), Option<Vec<PathBuf>>),
    Standing(oxide_core::default_browser::Standing),
    Chose(Result<(), String>),
    /// Bookmarks of a file.
    Marks(Result<oxide_core::bookmark_file::Read, String>),
    WroteMarks(Result<PathBuf, String>),
    /// What to do with a file of passwords.
    Passwords(crate::passwords::hub::Do),
}

pub(super) struct Prefs {
    /// The settings that everything knows about.
    applied: Option<u64>,
    stored: Instant,
    /// Another window changed something.
    news: Arc<AtomicBool>,
    /// Another window or program has told this one something.
    pub(super) words: Arc<AtomicBool>,
    /// All windows close, and this private one with them.
    pub(super) ends: Arc<AtomicBool>,
    /// The bookmarks, the history or the downloads aren't what they were.
    others: Arc<[AtomicBool; 3]>,
    /// The downloads of other windows.
    pub(super) elsewhere: Vec<oxide_core::downloads::Item>,
    done: (Sender<Done>, Receiver<Done>),
    /// A window of the system is open.
    pub(super) asking: bool,
    /// Held as long as this window is open.
    open: Option<std::fs::File>,
    /// Tabs are kept without the pages they had before.
    pub(super) forget_past: bool,
    pub(super) proxy: EventLoopProxy<Wake>,
}

/// A file that every window of a profile holds, to know whether it is the last.
pub(super) fn held(dir: &Path) -> Option<std::fs::File> {
    if dir.as_os_str().is_empty() {
        return None;
    }
    let file = std::fs::OpenOptions::new().read(true).write(true).create(true).truncate(false).open(dir.join("open.lock")).ok()?;
    file.lock_shared().ok()?;
    Some(file)
}

impl Prefs {
    /// Whether no other window has this profile open. Only for one that closes.
    fn is_last(&mut self) -> bool {
        let Some(f) = &self.open else { return true };
        f.unlock().is_ok() && f.try_lock().is_ok()
    }

    /// `base`: the profile of a private window.
    pub(super) fn new(proxy: EventLoopProxy<Wake>, profile: Option<&Profile>, base: Option<&Profile>, open: Option<std::fs::File>) -> Self {
        let [news, words, ends] = [const { AtomicBool::new(false) }; 3].map(Arc::new);
        if let Some(p) = base {
            let (ends, proxy) = (ends.clone(), proxy.clone());
            p.watch_private(move || {
                ends.store(true, Ordering::SeqCst);
                let _ = proxy.send_event(Wake);
            });
        }
        // (What others have in their lists is looked up at the start.)
        let others = Arc::new([const { AtomicBool::new(false) }; 3]);
        others[2].store(profile.is_some(), Ordering::SeqCst);
        if let Some(p) = profile.or(base) {
            let (news, words, others, proxy) = (news.clone(), words.clone(), others.clone(), proxy.clone());
            p.watch(move |what| {
                let of = match what {
                    News::Settings => &*news,
                    News::Words => &*words,
                    News::Bookmarks => &others[0],
                    News::History => &others[1],
                    News::Downloads => &others[2],
                };
                of.store(true, Ordering::SeqCst);
                proxy.send_event(Wake).is_ok()
            });
        }
        Prefs {
            applied: None,
            stored: Instant::now(),
            news,
            words,
            ends,
            others,
            elsewhere: Vec::new(),
            done: std::sync::mpsc::channel(),
            asking: false,
            open,
            forget_past: false,
            proxy,
        }
    }

    /// Does something on a thread of its own; [`WindowState::settings_news`] has the result.
    pub(super) fn background(&self, f: impl FnOnce() -> Done + Send + 'static) {
        let (tx, proxy) = (self.done.0.clone(), self.proxy.clone());
        let run = move || {
            let _ = tx.send(f());
            let _ = proxy.send_event(Wake);
        };
        if let Err(e) = std::thread::Builder::new().name("oxide-files".into()).spawn(run) {
            tracing::warn!(error = %e, "no thread for a file");
            let _ = self.done.0.send(Done::Nothing);
        }
    }
}

/// Settings and those of sites, as a profile has them.
type Rows = (Vec<(String, String)>, Vec<(String, String, String)>);

/// The settings a profile has, if they can be read.
pub(super) fn of_profile(p: &Profile) -> Option<Rows> {
    let told = |e: &oxide_core::profile::ProfileError| tracing::warn!(error = %e, "couldn't read the settings");
    Some((p.settings().inspect_err(told).ok()?, p.site_settings().inspect_err(told).ok()?))
}

/// What goes as the last window closes. Asked of the profile: another window may have
/// changed it a moment ago.
fn to_clear(s: &mut Settings, p: Option<&Profile>) -> ClearData {
    if let Some((values, sites)) = p.and_then(of_profile) {
        s.replace(values, sites);
    }
    ClearData {
        history: s.bool("exit.history"),
        cookies: s.bool("exit.cookies"),
        cache: s.bool("exit.cache"),
        passwords: false,
        range: crate::clear_data::TimeRange::AllTime,
    }
}

/// How new versions of Oxide come.
pub(super) fn wishes(s: &Settings) -> oxide_core::updates::Wishes {
    oxide_core::updates::Wishes {
        how: oxide_core::updates::How::of(s.get("updates.how")),
        early: s.get("updates.channel") == "early",
        metered: s.bool("updates.metered"),
    }
}

fn https(v: &str) -> HttpsMode {
    match v {
        "first" => HttpsMode::HttpsFirst,
        "off" => HttpsMode::Permissive,
        _ => HttpsMode::HttpsOnly,
    }
}

fn cookies(v: &str) -> CookiePolicy {
    match v {
        "no-third" => CookiePolicy::NoThirdParty,
        "none" => CookiePolicy::None,
        _ => CookiePolicy::All,
    }
}

fn autoplay(v: &str) -> Autoplay {
    match v {
        "muted" => Autoplay::Muted,
        "block" => Autoplay::Block,
        _ => Autoplay::Allow,
    }
}

fn permit(v: &str) -> Permit {
    match v {
        "allow" => Permit::Allow,
        "block" => Permit::Block,
        _ => Permit::Ask,
    }
}

/// The settings of a private window: what the user has allowed sites elsewhere doesn't
/// count, what they refused does.
pub(super) fn in_private((values, sites): Rows) -> Rows {
    let allows = |key: &str, value: &str| value == "allow" && matches!(key, "notifications" | "clipboard");
    (
        values.into_iter().filter(|(k, v)| !allows(k.strip_prefix("privacy.").unwrap_or(""), v)).collect(),
        sites.into_iter().filter(|(_, k, v)| !allows(k, v)).collect(),
    )
}

/// What the network and the pages have to keep to.
pub(super) fn policy(s: &Settings, private: bool) -> Policy {
    let mut sites: std::collections::HashMap<String, SitePolicy> = Default::default();
    for (site, key, value) in s.sites() {
        let of = match key {
            "https" | "cookies" | "autoplay" | "notifications" | "clipboard" => sites.entry(site.to_string()).or_default(),
            _ => continue,
        };
        match key {
            "https" => of.https = Some(https(value)),
            "cookies" => of.cookies = Some(cookies(value)),
            // (Windows would keep them on the disk.)
            "notifications" => of.notifications = Some(if private { Permit::Block } else { permit(value) }),
            "clipboard" => of.clipboard = Some(permit(value)),
            _ => of.autoplay = Some(autoplay(value)),
        }
    }
    Policy {
        https: https(s.get("privacy.https")),
        no_http3: !s.bool("privacy.http3"),
        nothing_ahead: !s.bool("privacy.ahead"),
        cookies: cookies(s.get("privacy.cookies")),
        autoplay: autoplay(s.get("privacy.autoplay")),
        notifications: if private { Permit::Block } else { permit(s.get("privacy.notifications")) },
        clipboard: permit(s.get("privacy.clipboard")),
        languages: s.lines("page.languages").map(str::to_string).collect(),
        sites,
    }
}

/// Tells the ad blocker what counts.
pub(super) fn set_filters(f: &oxide_net::filter::Filters, s: &Settings) {
    f.set_on(s.bool("blocker.on"));
    f.set_off_sites(s.lines("blocker.off-sites").filter_map(crate::settings::site_named));
    f.set_lists(Lists {
        known: s.get("blocker.lists").split_whitespace().map(str::to_string).collect(),
        own: s.lines("blocker.own-lists").map(str::to_string).collect(),
        rules: s.lines("blocker.rules").map(str::to_string).collect(),
    });
}

/// The ending of a file's name, if it is a plain one: it goes into a list where `*` and `;`
/// have a meaning.
#[cfg(any(windows, test))]
fn ending(name: &str) -> Option<&str> {
    let (start, end) = name.rsplit_once('.')?;
    (!start.is_empty() && (1..=10).contains(&end.len()) && end.bytes().all(|b| b.is_ascii_alphanumeric())).then_some(end)
}

pub(crate) fn write_new(path: &Path, text: &str, replace: bool) -> Result<(), String> {
    // Whole or not at all: what is there goes only once the new one is written.
    let file = if replace { path.with_added_extension("part") } else { path.to_path_buf() };
    let mut how = std::fs::OpenOptions::new();
    let how = if replace { how.create(true).truncate(true) } else { how.create_new(true) };
    let put = how.write(true).open(&file).and_then(|mut f| {
        let written = f.write_all(text.as_bytes()).and_then(|()| f.sync_all());
        drop(f);
        written
            .and_then(|()| if replace { std::fs::rename(&file, path) } else { Ok(()) })
            .inspect_err(|_| drop(std::fs::remove_file(&file)))
    });
    put.map_err(|e| match e.kind() {
        std::io::ErrorKind::AlreadyExists => "There is a file with this name already: choose another one.".into(),
        std::io::ErrorKind::NotFound => "There is no such folder.".into(),
        _ => format!("The file couldn't be written: {e}"),
    })
}

fn read_text(path: &Path) -> Result<String, String> {
    let mut text = Vec::new();
    let f = std::fs::File::open(path).map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => "There is no such file.".to_string(),
        _ => format!("The file couldn't be read: {e}"),
    })?;
    f.take(file::MAX_FILE as u64 + 1).read_to_end(&mut text).map_err(|e| format!("The file couldn't be read: {e}"))?;
    if text.len() > file::MAX_FILE {
        return Err("The file is too large.".into());
    }
    String::from_utf8(text).map_err(|_| "This isn't a file from Oxide.".into())
}

impl WindowState {
    /// Makes everything keep to the settings, if they are others than last time.
    pub(super) fn apply_settings(&mut self) {
        let s = &self.shell.settings;
        if self.prefs.applied == Some(s.revision()) {
            return;
        }
        self.prefs.applied = Some(s.revision());
        self.loader.set_policy(policy(s, self.shell.private));
        if let Some(f) = &self.shell.shield.filters {
            set_filters(f, s);
        }
        if let Some(u) = &self.shell.update.updates {
            u.set_wishes(wishes(s));
        }
        let folder = Some(s.get("downloads.folder")).filter(|f| !f.is_empty()).map(PathBuf::from);
        self.loader.downloads().set_place(folder.or_else(oxide_core::downloads::default_dir), s.bool("downloads.ask"));
        self.gfx.text.set_ui_fonts(s.get("look.font"), s.get("look.mono-font"));
        let of = |k| s.get(k).to_string();
        let fonts = oxide_gfx::PageFonts { serif: of("page.font"), sans: of("page.sans-font"), mono: of("page.mono-font") };
        self.gfx.text.set_page_fonts(&Arc::new(fonts));
        self.shell.browser.https_mode = https(s.get("privacy.https"));
        let minutes = s.number("tabs.sleep");
        self.shell.browser.sleep_after = (minutes > 0.0).then(|| Duration::from_secs_f32(minutes * 60.0));
        self.shell.reduced_motion = look::reduced_motion(s);
    }

    /// Writes what the user changed, a little later (`force`: now). Returns when to come back.
    pub(super) fn store_settings(&mut self, force: bool) -> Option<Instant> {
        // (What is changed in a private window counts there, and until it closes.)
        if !self.shell.settings.has_changes() || self.shell.private {
            return None;
        }
        let due = self.prefs.stored + STORE_EVERY;
        let now = Instant::now();
        if !force && now < due {
            return Some(due);
        }
        self.prefs.stored = now;
        let changes = self.shell.settings.take_changes();
        let rows = changes.iter().map(|c| match c {
            Change::All { key, value } => (None, key.as_str(), value.as_deref()),
            Change::Site { site, key, value } => (Some(site.as_str()), key.as_str(), value.as_deref()),
        });
        if let Some(Err(e)) = self.profile.as_mut().map(|p| p.save_settings(rows)) {
            tracing::warn!(error = %e, "couldn't save the settings");
            self.shell.settings.keep_changes(changes);
            return Some(now + RETRY_EVERY);
        }
        None
    }

    /// Takes over what other windows changed, and files that were read or written. True if
    /// anything did.
    pub(super) fn settings_news(&mut self) -> bool {
        let mut changed = false;
        if self.prefs.news.swap(false, Ordering::SeqCst)
            && let Some(p) = self.profile.as_ref().or(self.base.as_ref())
        {
            match of_profile(p).map(|rows| if self.shell.private { in_private(rows) } else { rows }) {
                Some((values, sites)) => changed |= self.shell.settings.replace(values, sites),
                // What is known stays, and it tries again soon.
                None => {
                    self.prefs.news.store(true, Ordering::SeqCst);
                    let proxy = self.prefs.proxy.clone();
                    let wait = move || {
                        std::thread::sleep(Duration::from_secs(1));
                        let _ = proxy.send_event(Wake);
                    };
                    let _ = std::thread::Builder::new().name("oxide-settings".into()).spawn(wait);
                }
            }
        }
        changed |= self.other_news();
        while let Ok(done) = self.prefs.done.1.try_recv() {
            changed = true;
            // (Those have no window of the system that is waited for.)
            if !matches!(done, Done::Standing(_) | Done::Chose(_)) {
                self.prefs.asking = false;
            }
            let (page, s) = (&mut self.shell.settings_page, &mut self.shell.settings);
            match done {
                Done::Nothing => {}
                Done::Folder(path) => page.folder(s, &path),
                Done::Read(what, Ok(text)) => page.read(what, &text, s),
                Done::Wrote(what, Ok(path)) => page.say(what, format!("Written to {}", path.display())),
                Done::Read(what, Err(e)) | Done::Wrote(what, Err(e)) => page.say(what, e),
                Done::Standing(s) => page.standing = Some(s),
                Done::Chose(r) => page.unopened = r.err(),
                Done::Files(to, paths) => self.give_files(to, paths),
                Done::Marks(Err(e)) | Done::WroteMarks(Err(e)) => self.shell.bookmarks_page.note = Some(e),
                Done::Passwords(what) => {
                    self.password_action(crate::passwords::PasswordAction::Page(what));
                }
                Done::WroteMarks(Ok(path)) => self.shell.bookmarks_page.note = Some(format!("Written to {}", path.display())),
                Done::Marks(Ok(read)) => self.shell.import_bookmarks(read),
                Done::Place(id, None) => {
                    self.loader.downloads().cancel(id);
                    self.show_downloads();
                }
                Done::Place(id, Some(path)) => {
                    // (The system has asked about a file that is there.)
                    let good = self.loader.downloads().allow_as(id, &path, true);
                    if good {
                        remember_place(&mut self.shell.settings, &path);
                    }
                    self.shell.downloads.misplaced = (!good).then_some(id);
                    self.show_downloads();
                }
            }
        }
        changed
    }

    /// Takes over what other windows did to the bookmarks, the history and their downloads.
    fn other_news(&mut self) -> bool {
        let [marks, mut past, mut downloads] = [0, 1, 2].map(|i| self.prefs.others[i].swap(false, Ordering::SeqCst));
        if self.shell.private {
            (past, downloads) = (false, false);
        }
        let Some(p) = self.profile.as_ref().or(self.base.as_ref()) else { return false };
        // (What can't be read now is read the next time something happens.)
        let later = |i: usize| self.prefs.others[i].store(true, Ordering::SeqCst);
        if marks {
            match p.bookmarks() {
                Ok(b) => self.shell.browser.bookmarks = b,
                Err(_) => later(0),
            }
            self.shell.bookmarks_page.changed();
        }
        if past {
            match p.history() {
                Ok(h) => self.shell.browser.history = h,
                Err(_) => later(1),
            }
            self.shell.history_page.changed();
        }
        if downloads {
            match p.other_downloads() {
                Ok(d) => self.prefs.elsewhere = d,
                Err(_) => later(2),
            }
            self.show_downloads();
        }
        if marks || past {
            self.shell.palette.invalidate();
        }
        marks || past || downloads
    }

    /// The list of downloads, with those of other windows.
    pub(super) fn show_downloads(&mut self) {
        self.shell.downloads.set(crate::downloads::together(self.loader.downloads().items(), &self.prefs.elsewhere));
    }

    pub(super) fn mark_file(&mut self, a: FileAction) {
        use oxide_core::bookmark_file;
        // Off the screen nobody can choose one: a test says which.
        let chosen =
            |p: Option<PathBuf>| p.or_else(|| std::env::var_os("OXIDE_CHOOSE").filter(|_| self.capture.is_some()).map(PathBuf::from));
        let read = |path: &Path| {
            let mut bytes = Vec::new();
            let f = std::fs::File::open(path).map_err(|e| format!("The file couldn't be read: {e}"))?;
            f.take(bookmark_file::MAX_BYTES as u64 + 1).read_to_end(&mut bytes).map_err(|e| format!("The file couldn't be read: {e}"))?;
            if bytes.len() > bookmark_file::MAX_BYTES {
                return Err("The file is too large.".into());
            }
            bookmark_file::read(&bytes)
                .ok_or_else(|| "This isn't a file with bookmarks: a browser writes one as it exports them.".to_string())
        };
        match a {
            FileAction::Import(path) => match chosen(path) {
                Some(path) => self.prefs.background(move || Done::Marks(read(&path))),
                #[cfg(windows)]
                None => self.ask_path(
                    |d| d.add_filter("Bookmarks", &["html", "htm"]).add_filter("All files", &["*"]),
                    |d| d.pick_file(),
                    move |path| Done::Marks(read(&path)),
                    Done::Nothing,
                ),
                #[cfg(not(windows))]
                None => {}
            },
            FileAction::Export(path) => {
                let marks = self.shell.browser.bookmarks.clone();
                match path {
                    Some(path) => {
                        self.prefs.background(move || Done::WroteMarks(write_new(&path, &marks.to_file(), false).map(|()| path)));
                    }
                    #[cfg(windows)]
                    None => self.ask_path(
                        |d| d.set_file_name("Bookmarks.html").add_filter("Bookmarks", &["html"]),
                        |d| d.save_file(),
                        move |path| Done::WroteMarks(write_new(&path, &marks.to_file(), true).map(|()| path)),
                        Done::Nothing,
                    ),
                    #[cfg(not(windows))]
                    None => {}
                }
            }
        }
    }

    /// Has the user choose a file or folder in a window of the system.
    #[cfg(windows)]
    pub(super) fn ask_path<T: Send + 'static>(
        &mut self,
        set: impl FnOnce(rfd::FileDialog) -> rfd::FileDialog,
        ask: impl FnOnce(rfd::FileDialog) -> Option<T> + Send + 'static,
        then: impl FnOnce(T) -> Done + Send + 'static,
        otherwise: Done,
    ) {
        // One at a time, and none over a window nobody sees.
        if self.prefs.asking || self.capture.is_some() {
            return;
        }
        self.prefs.asking = true;
        let dialog = set(rfd::FileDialog::new().set_parent(&*self.window));
        self.prefs.background(move || ask(dialog).map_or(otherwise, then));
    }

    /// Opens the picker of a control in a page. (The user did something there just now.)
    pub(super) fn open_picker(&mut self, tab: TabId, nav: u64, node: oxide_html::NodeId) -> bool {
        use oxide_core::page::Control;
        let Some((_, page)) = self.shell.page_of(tab).filter(|_| self.shell.on_screen(tab, nav)) else { return false };
        // One at a time.
        if self.prefs.asking || self.shell.picker.is_some() || self.shell.select.is_some() {
            return false;
        }
        match Control::of(&page, node) {
            Some(Control::Select) => self.shell.open_select_for_page(tab, nav, node),
            Some(Control::File { many, accept }) => {
                // Each time takes an act of its own.
                if self.clicks.spend(&self.shell, tab) {
                    self.ask_files((tab, nav, node), many, &accept);
                }
                false
            }
            Some(_) => {
                let at = self.input.mouse.unwrap_or_default();
                self.shell.open_picker_for_page(tab, nav, node, at)
            }
            None => false,
        }
    }

    /// Has the user choose files for a page.
    fn ask_files(&mut self, to: (TabId, u64, oxide_html::NodeId), many: bool, accept: &str) {
        // Off the screen nobody can: a test says which ones.
        if self.capture.is_some() {
            let files = std::env::var_os("OXIDE_CHOOSE").map(|v| std::env::split_paths(&v).collect());
            return self.give_files(to, files);
        }
        #[cfg(windows)]
        {
            let endings = oxide_core::files::endings(accept);
            self.ask_path(
                |d| if endings.is_empty() { d } else { d.add_filter("What the page asks for", &endings).add_filter("All files", &["*"]) },
                move |d| if many { d.pick_files() } else { d.pick_file().map(|f| vec![f]) },
                move |files| Done::Files(to, Some(files)),
                Done::Files(to, None),
            );
        }
        #[cfg(not(windows))]
        let _ = (many, accept);
    }

    /// The files go to the page that asked, if it is still there and still wants some.
    fn give_files(&mut self, (tab, nav, node): (TabId, u64, oxide_html::NodeId), files: Option<Vec<PathBuf>>) {
        let Some(oxide_core::page::Control::File { many, .. }) =
            self.shell.page_of(tab).filter(|(n, _)| *n == nav).and_then(|(_, p)| oxide_core::page::Control::of(&p, node))
        else {
            return;
        };
        let files = files.map(|mut f| {
            f.truncate(if many { oxide_core::files::MAX_CHOSEN } else { 1 });
            f
        });
        if let Some(host) = self.loader.host(tab).filter(|h| h.nav() == nav) {
            host.choose_files(node, files);
        }
    }

    /// Files were dropped on the window. The page there gets them.
    pub(super) fn drop_files(&mut self, at: oxide_gfx::Point, mut files: Vec<PathBuf>) {
        // (Not through something of the window's own that covers it.)
        let s = &self.shell;
        let covered = s.palette.open
            || s.arrange.is_open()
            || s.clear_data.open
            || self.prefs.asking
            || s.picker.is_some()
            || s.select.is_some()
            || s.page_menu.is_some()
            || s.bar_menu.is_some()
            || s.over.iter().any(|r| r.contains(at));
        let Some((tab, node, at)) = crate::scrolling::page_at(&self.shell, at).filter(|_| !covered) else { return };
        files.truncate(oxide_core::files::MAX_CHOSEN);
        let nav = self.shell.page_of(tab).map(|(nav, _)| nav);
        if let Some(host) = self.loader.host(tab).filter(|h| Some(h.nav()) == nav) {
            host.drop_files(node, at, files);
        }
    }

    /// Where the pointer is: while something is dragged from another program, the window
    /// doesn't hear of it.
    pub(super) fn pointer_now(&self) -> Option<oxide_gfx::Point> {
        #[cfg(windows)]
        {
            let mut p = windows_sys::Win32::Foundation::POINT::default();
            // SAFETY: it only writes the struct.
            let ok = unsafe { windows_sys::Win32::UI::WindowsAndMessaging::GetCursorPos(&mut p) } != 0;
            let origin = self.window.inner_position().ok().filter(|_| ok)?;
            let s = self.gfx.scale();
            Some(oxide_gfx::Point::new((p.x - origin.x) as f32 / s, (p.y - origin.y) as f32 / s))
        }
        #[cfg(not(windows))]
        self.input.mouse
    }

    pub(super) fn settings_action(&mut self, a: SettingsAction) {
        match a {
            SettingsAction::ClearSite(site) => self.clear_site(&site),
            SettingsAction::LookDefault => self.prefs.background(|| Done::Standing(oxide_core::default_browser::look())),
            // (No window of the system over one that nobody sees.)
            SettingsAction::ChooseDefault if self.capture.is_some() => {}
            SettingsAction::ChooseDefault => self.prefs.background(|| Done::Chose(oxide_core::default_browser::choose())),
            SettingsAction::Export(what, Some(path)) => {
                let text = self.shell.settings_page.content(what, &self.shell.settings);
                self.prefs.background(move || Done::Wrote(what, write_new(&path, &text, false).map(|()| path)));
            }
            SettingsAction::Import(what, Some(path)) => self.prefs.background(move || Done::Read(what, read_text(&path))),
            #[cfg(windows)]
            SettingsAction::Export(what, None) => {
                let text = self.shell.settings_page.content(what, &self.shell.settings);
                let name = if what == What::Theme { "Oxide theme.json" } else { "Oxide settings.json" };
                self.ask_path(
                    |d| d.set_file_name(name).add_filter("JSON", &["json"]),
                    |d| d.save_file(),
                    move |path| Done::Wrote(what, write_new(&path, &text, true).map(|()| path)),
                    Done::Nothing,
                );
            }
            #[cfg(windows)]
            SettingsAction::Import(what, None) => {
                self.ask_path(
                    |d| d.add_filter("JSON", &["json"]),
                    |d| d.pick_file(),
                    move |path| Done::Read(what, read_text(&path)),
                    Done::Nothing,
                );
            }
            #[cfg(windows)]
            SettingsAction::PickFolder => self.ask_path(|d| d, |d| d.pick_folder(), Done::Folder, Done::Nothing),
            #[cfg(not(windows))]
            _ => {}
        }
    }

    /// Has the user say where a file goes. `only`: they asked for just that, so closing the
    /// system's window means that they don't want it.
    pub(super) fn ask_place(&mut self, id: DownloadId, only: bool) {
        #[cfg(windows)]
        {
            let list = self.loader.downloads();
            let Some(name) = list.items().into_iter().find(|i| i.id == id).map(|i| i.name) else { return };
            let dir = self.shell.settings.get("downloads.save-as");
            let dir = if dir.is_empty() { list.dir() } else { Some(PathBuf::from(dir)) };
            self.ask_path(
                |mut d| {
                    // Windows may not show the ending. It then adds it to a name without one.
                    if let Some(ending) = ending(&name) {
                        d = d.add_filter(format!("{} file", ending.to_uppercase()), &[ending]).add_filter("All files", &["*"]);
                    }
                    if let Some(dir) = dir {
                        d = d.set_directory(dir);
                    }
                    d.set_file_name(name)
                },
                |d| d.save_file(),
                move |path| Done::Place(id, Some(path)),
                if only { Done::Place(id, None) } else { Done::Nothing },
            );
        }
        #[cfg(not(windows))]
        let _ = (id, only);
    }

    pub(super) fn shield_action(&mut self, a: ShieldAction, event_loop: &ActiveEventLoop) {
        let s = &mut self.shell.settings;
        match a {
            ShieldAction::Update => {
                if let Some(f) = &self.shell.shield.filters {
                    f.update_now();
                }
                return;
            }
            ShieldAction::All(on) => drop(s.set("blocker.on", if on { "1" } else { "0" })),
            ShieldAction::Site(on) => {
                let Some(tab) = self.shell.browser.active_tab().map(|t| t.id) else { return };
                let Some(site) = self.shell.site_of(tab) else { return };
                let s = &mut self.shell.settings;
                let mut sites: Vec<String> = s
                    .lines("blocker.off-sites")
                    .filter(|l| crate::settings::site_named(l).as_ref() != Some(&site))
                    .map(str::to_string)
                    .collect();
                if !on {
                    sites.push(site);
                }
                s.set("blocker.off-sites", &sites.join("\n"));
            }
        }
        // The page shows it at once.
        self.apply_settings();
        self.apply(Action::Run(Command::Reload), event_loop);
    }

    /// The user goes on to a site that has no secure connection.
    pub(super) fn allow_plain(&mut self, tab: TabId) {
        if allow_plain(&mut self.shell, tab) {
            self.apply_settings();
            self.shell.browser.reload(tab);
        }
    }

    pub(super) fn popup_action(&mut self, a: PopupAction) {
        let (PopupAction::Open(tab) | PopupAction::Allow(tab) | PopupAction::Close(tab)) = a;
        // The page may have gone since the user saw this.
        let browser = &self.shell.browser;
        self.shell.popups.retain(|t, nav| browser.tab_any(t).is_some_and(|t| t.nav == nav));
        let Some(blocked) = self.shell.popups.take(tab) else { return };
        if matches!(a, PopupAction::Allow(_))
            && let Some(site) = self.shell.site_of(tab)
        {
            self.shell.settings.set_site(&site, "popups", Some("allow"));
        }
        if !matches!(a, PopupAction::Close(_)) {
            self.clicks.open_blocked(&mut self.shell, blocked);
        }
    }

    /// What a page is told about the window: `width` and `height` in its own px.
    pub(super) fn media_for(&self, tab: TabId, width: f32, height: f32) -> MediaContext {
        let s = &self.shell.settings;
        MediaContext {
            width,
            height,
            dark: match s.get("look.pages") {
                "dark" => true,
                "window" => self.shell.theme().mode == ThemeMode::Dark,
                _ => false,
            },
            // What the user has set for the screen counts as well as the zoom.
            device_pixel_ratio: self.shell.zoom_of(tab) * self.gfx.scale(),
            reduced_motion: self.shell.reduced_motion,
            font_size: s.number("page.font-size"),
            min_font_size: s.number("page.min-size"),
        }
    }

    /// Requests stopped on the page of the active tab and in its frames.
    pub(super) fn blocked_now(&self) -> usize {
        let Some(tab) = self.shell.browser.active_tab().map(|t| t.id) else { return 0 };
        self.logs_of(tab).map(|l| l.lock().blocked).sum()
    }

    fn logs_of(&self, tab: TabId) -> impl Iterator<Item = oxide_core::devtools::SharedLog> {
        let frames = self.shell.frames.all().map(|f| f.id).filter(move |&f| self.shell.frames.within(f, tab));
        std::iter::once(tab).chain(frames).filter_map(|t| self.loader.devtools_log(t))
    }

    /// What the ad blocker's button and panel say.
    pub(super) fn note_blocked(&mut self) {
        self.shell.shield.blocked = self.blocked_now();
        if self.shell.shield.open
            && let Some(tab) = self.shell.browser.active_tab().map(|t| t.id)
        {
            let logs: Vec<_> = self.logs_of(tab).collect();
            let stopped = logs.iter().flat_map(|l| l.lock().stopped.iter().cloned().collect::<Vec<_>>());
            self.shell.shield.stopped = crate::shield::by_server(stopped);
        }
    }

    /// Forgets what the user wants forgotten each time.
    pub(super) fn clear_on_exit(&mut self) {
        // No page writes anything any more: not after another window has cleared it all either.
        self.loader.retain(|_| false);
        if self.shell.private {
            return;
        }
        // Another window may be using it all: the last one does this. (Not knowing isn't
        // being the last.)
        if (self.profile.is_some() && self.prefs.open.is_none()) || !self.prefs.is_last() {
            return;
        }
        let choice = to_clear(&mut self.shell.settings, self.profile.as_ref());
        if choice.history || choice.cookies || choice.cache {
            self.prefs.forget_past = choice.history;
            self.clear_browsing_data(choice, true);
        }
    }
}

/// The next file is likely to go to the same folder, also after a restart.
fn remember_place(s: &mut Settings, file: &std::path::Path) {
    if let Some(dir) = file.parent().and_then(|d| d.to_str()) {
        s.set("downloads.save-as", dir);
    }
}

/// Lets the browser reach a site without protection, if it is what keeps the tab from it.
/// The button for it is on the window's own error page.
fn allow_plain(shell: &mut crate::shell::Shell, tab: TabId) -> bool {
    let Some(oxide_core::LoadState::Failed(oxide_core::page::PageError::Net(oxide_net::NetError::HttpsOnly(host)))) =
        shell.browser.tab(tab).map(|t| &t.load)
    else {
        return false;
    };
    let Ok(url) = oxide_net::Url::parse(&format!("http://{host}/")) else { return false };
    shell.settings.set_site(&oxide_net::cookies::site_of(&url), "https", Some("off"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn save_as_begins_where_it_ended() {
        let mut s = Settings::default();
        let dir = std::env::temp_dir().join("oxide ü");
        remember_place(&mut s, &dir.join("a.txt"));
        assert_eq!(s.get("downloads.save-as"), dir.to_str().unwrap());
        assert!(!s.take_changes().is_empty(), "it is written down, for the next start");
    }

    #[test]
    fn only_the_site_that_failed_is_allowed() {
        use oxide_core::page::PageError;
        use oxide_net::NetError;
        let mut shell = crate::shell::Shell::new(crate::tokens::ThemeMode::Dark);
        let tab = shell.browser.open_tab("http://www.old.test/");
        assert!(!allow_plain(&mut shell, tab), "it still loads");
        let fail = |shell: &mut crate::shell::Shell, e| {
            shell.browser.tab_mut(tab).unwrap().load = oxide_core::LoadState::Failed(PageError::Net(e))
        };
        fail(&mut shell, NetError::Tls("expired".into()));
        assert!(!allow_plain(&mut shell, tab), "a bad certificate is another matter");
        fail(&mut shell, NetError::HttpsOnly("www.old.test".into()));
        assert!(allow_plain(&mut shell, tab));
        assert_eq!(shell.settings.sites().collect::<Vec<_>>(), [("old.test", "https", "off")]);
    }

    #[test]
    fn settings_become_the_policy_of_the_network() {
        let mut s = Settings::default();
        assert_eq!(policy(&s, false).https, HttpsMode::HttpsOnly);
        for (k, v) in
            [("privacy.cookies", "no-third"), ("privacy.autoplay", "block"), ("page.languages", "pt-BR\nen"), ("privacy.https", "first")]
        {
            assert!(s.set(k, v));
        }
        s.set_site("a.test", "https", Some("off"));
        s.set_site("a.test", "zoom", Some("150"));
        s.set_site("b.test", "zoom", Some("150"));
        let p = policy(&s, false);
        assert_eq!((p.https, p.cookies, p.autoplay), (HttpsMode::HttpsFirst, CookiePolicy::NoThirdParty, Autoplay::Block));
        assert_eq!(p.languages, ["pt-BR", "en"]);
        assert_eq!(p.sites.len(), 1, "zoom is no matter of the network's");
        assert_eq!(p.sites["a.test"], SitePolicy { https: Some(HttpsMode::Permissive), ..Default::default() });
    }

    #[test]
    fn endings_are_plain() {
        assert_eq!(ending("My page.v2.html"), Some("html"));
        assert_eq!(ending("a.tar.gz"), Some("gz"));
        for none in ["README", ".profile", "a.", "a.b c", "a.*;x", "a.averyverylongone", "a.é"] {
            assert_eq!(ending(none), None, "{none}");
        }
    }

    #[test]
    fn files_are_read_and_written_with_care() {
        let dir = std::env::temp_dir().join(format!("oxide-prefs-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("s.json");
        assert!(write_new(&path, "one", false).is_ok());
        assert!(write_new(&path, "two", false).is_err(), "a path that was typed overwrites nothing");
        assert_eq!(read_text(&path).unwrap(), "one");
        assert!(write_new(&path, "2", true).is_ok());
        assert_eq!(read_text(&path).unwrap(), "2");
        std::fs::write(&path, vec![b' '; file::MAX_FILE + 1]).unwrap();
        assert!(read_text(&path).is_err() && read_text(&dir.join("none")).is_err());
        assert!(write_new(&dir.join("no/such.json"), "x", false).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The other window's choice counts, though this one hasn't heard of it yet.
    #[test]
    fn what_goes_at_the_end_is_what_the_profile_says() {
        let dir = std::env::temp_dir().join(format!("oxide-exit-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (mut other, mine) = (Profile::open(&dir).unwrap(), Profile::open(&dir).unwrap());
        let mut s = Settings::default();
        other.save_settings([(None, "exit.history", Some("1"))]).unwrap();
        let c = to_clear(&mut s, Some(&mine));
        assert!(c.history && !c.cookies);
        other.save_settings([(None, "exit.history", None)]).unwrap();
        assert!(!to_clear(&mut s, Some(&mine)).history);
        assert!(!to_clear(&mut s, None).history);
        drop((other, mine));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
