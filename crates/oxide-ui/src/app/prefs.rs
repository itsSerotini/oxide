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
use oxide_core::profile::Profile;
use oxide_css::media::MediaContext;
use oxide_net::filter::Lists;
use oxide_net::{Autoplay, CookiePolicy, HttpsMode, Policy, SitePolicy};
use winit::event_loop::EventLoopProxy;

use crate::clear_data::ClearData;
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
    Standing(oxide_core::default_browser::Standing),
    Chose(Result<(), String>),
}

pub(super) struct Prefs {
    /// The settings that everything knows about.
    applied: Option<u64>,
    stored: Instant,
    /// Another window changed something.
    news: Arc<AtomicBool>,
    /// Another window or program has told this one something.
    pub(super) words: Arc<AtomicBool>,
    done: (Sender<Done>, Receiver<Done>),
    /// A window of the system is open.
    asking: bool,
    /// Held as long as this window is open.
    open: Option<std::fs::File>,
    /// Tabs are kept without the pages they had before.
    pub(super) forget_past: bool,
    proxy: EventLoopProxy<Wake>,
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

    pub(super) fn new(proxy: EventLoopProxy<Wake>, profile: Option<&Profile>, open: Option<std::fs::File>) -> Self {
        let (news, words) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicBool::new(false)));
        if let Some(p) = profile {
            let (news, words, proxy) = (news.clone(), words.clone(), proxy.clone());
            p.watch(move |settings| {
                if settings { &news } else { &words }.store(true, Ordering::SeqCst);
                proxy.send_event(Wake).is_ok()
            });
        }
        Prefs {
            applied: None,
            stored: Instant::now(),
            news,
            words,
            done: std::sync::mpsc::channel(),
            asking: false,
            open,
            forget_past: false,
            proxy,
        }
    }

    /// Does something on a thread of its own; [`WindowState::settings_news`] has the result.
    fn background(&self, f: impl FnOnce() -> Done + Send + 'static) {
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

/// The settings a profile has, if they can be read.
#[allow(clippy::type_complexity)]
pub(super) fn of_profile(p: &Profile) -> Option<(Vec<(String, String)>, Vec<(String, String, String)>)> {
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
        range: crate::clear_data::TimeRange::AllTime,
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

/// What the network and the pages have to keep to.
pub(super) fn policy(s: &Settings) -> Policy {
    let mut sites: std::collections::HashMap<String, SitePolicy> = Default::default();
    for (site, key, value) in s.sites() {
        let of = match key {
            "https" | "cookies" | "autoplay" => sites.entry(site.to_string()).or_default(),
            _ => continue,
        };
        match key {
            "https" => of.https = Some(https(value)),
            "cookies" => of.cookies = Some(cookies(value)),
            _ => of.autoplay = Some(autoplay(value)),
        }
    }
    Policy {
        https: https(s.get("privacy.https")),
        cookies: cookies(s.get("privacy.cookies")),
        autoplay: autoplay(s.get("privacy.autoplay")),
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

fn write_new(path: &Path, text: &str, replace: bool) -> Result<(), String> {
    // Whole or not at all: what is there goes only once the new one is written.
    let file = if replace { path.with_extension("json.part") } else { path.to_path_buf() };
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
        self.loader.set_policy(policy(s));
        if let Some(f) = &self.shell.shield.filters {
            set_filters(f, s);
        }
        if let Some(u) = &self.shell.update.updates {
            u.set_automatic(s.bool("updates.auto"));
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
        if !self.shell.settings.has_changes() {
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
            && let Some(p) = &self.profile
        {
            match of_profile(p) {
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
                Done::Place(id, None) => {
                    self.loader.downloads().cancel(id);
                    self.shell.downloads.set(self.loader.downloads().items());
                }
                Done::Place(id, Some(path)) => {
                    // (The system has asked about a file that is there.)
                    let good = self.loader.downloads().allow_as(id, &path, true);
                    self.shell.downloads.misplaced = (!good).then_some(id);
                    self.shell.downloads.set(self.loader.downloads().items());
                }
            }
        }
        changed
    }

    /// Has the user choose a file or folder in a window of the system.
    #[cfg(windows)]
    fn ask_path(
        &mut self,
        set: impl FnOnce(rfd::FileDialog) -> rfd::FileDialog,
        ask: impl FnOnce(rfd::FileDialog) -> Option<PathBuf> + Send + 'static,
        then: impl FnOnce(PathBuf) -> Done + Send + 'static,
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

    pub(super) fn settings_action(&mut self, a: SettingsAction) {
        match a {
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
            let dir = list.dir();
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
            device_pixel_ratio: self.shell.zoom_of(tab),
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
        // Another window may be using it all: the last one does this.
        if !self.prefs.is_last() {
            return;
        }
        let choice = to_clear(&mut self.shell.settings, self.profile.as_ref());
        if choice.history || choice.cookies || choice.cache {
            self.prefs.forget_past = choice.history;
            // No page writes anything any more.
            self.loader.retain(|_| false);
            self.clear_browsing_data(choice);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_become_the_policy_of_the_network() {
        let mut s = Settings::default();
        assert_eq!(policy(&s).https, HttpsMode::HttpsOnly);
        for (k, v) in
            [("privacy.cookies", "no-third"), ("privacy.autoplay", "block"), ("page.languages", "pt-BR\nen"), ("privacy.https", "first")]
        {
            assert!(s.set(k, v));
        }
        s.set_site("a.test", "https", Some("off"));
        s.set_site("a.test", "zoom", Some("150"));
        s.set_site("b.test", "zoom", Some("150"));
        let p = policy(&s);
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
