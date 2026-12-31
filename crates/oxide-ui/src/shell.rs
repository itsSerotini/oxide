//! Browser-window state that is not part of the browser model: layout, appearance,
//! palette and scroll positions. Applies [`Action`]s produced by the chrome.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use oxide_core::{Browser, GroupId, TabId};

use crate::commands::Command;
use crate::palette::{Palette, PaletteAction, Target};
use crate::settings::{Section, Settings, engines, look};
use crate::tokens::{Spacing, Theme, ThemeMode};

/// Things the window itself must do; handled by the event loop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowAction {
    Minimize,
    ToggleMaximize,
    Close,
    /// All windows of this profile. Their tabs come back next time.
    CloseAll,
    /// Another window.
    New,
    /// One that leaves nothing behind.
    NewPrivate,
    ToggleFullscreen,
    /// The page of the active tab becomes a file.
    SavePage,
    /// The list of passwords, at the field the user is in.
    FillPassword,
}

/// Pointer activity over a page, with the element under the pointer.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum PageEvent {
    /// Reported every frame the pointer is over the page.
    Hover(Option<oxide_html::NodeId>),
    /// Where the pointer is over the page (viewport CSS px), every frame it is there.
    Pointer(f32, f32),
    /// A button (0: primary, 1: middle, 2: secondary) pressed / released over the page.
    Down(Option<oxide_html::NodeId>, u16),
    Up(Option<oxide_html::NodeId>, u16),
    /// A press or drag in a text field: the caret goes here (`true`: extending the
    /// selection).
    Caret(oxide_html::NodeId, usize, bool),
    /// The user has selected this much of the page's text, or no longer any.
    Select(Option<(oxide_layout::texts::Point, oxide_layout::texts::Point)>),
}

/// Everything the chrome can ask for. Collected during a frame, applied after it.
#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    Run(Command),
    Activate(TabId),
    Close(TabId),
    ToggleMute(TabId),
    ToggleGroup(GroupId),
    /// What the user does with tabs, groups and workspaces.
    Arrange(crate::arrange::Do),
    OpenPalette(Option<String>, Target),
    ClosePalette,
    Palette(PaletteAction),
    Window(WindowAction),
    SidebarWidth(f32),
    /// Follow a link (resolved URL) in a tab, or in a new tab.
    Navigate {
        tab: TabId,
        url: String,
        new_tab: bool,
    },
    /// Pointer activity over a page (hit-tested element; `None`: no element). Routed to
    /// the page thread by `app.rs`.
    PageInput {
        tab: TabId,
        event: PageEvent,
    },
    /// A click inside a page: dispatched to the page's scripts if it has any (handled in
    /// `app.rs`, which owns the loader), otherwise a plain link follow.
    PageClick {
        tab: TabId,
        node: Option<oxide_html::NodeId>,
        link: Option<String>,
        new_tab: bool,
    },
    /// Show the popup of a page's `<select>`.
    OpenSelect {
        tab: TabId,
        node: oxide_html::NodeId,
    },
    /// The user picked an option in a select popup (routed to the page by `app.rs`).
    SelectOption {
        tab: TabId,
        nav: u64,
        node: oxide_html::NodeId,
        index: usize,
    },
    CloseSelect,
    /// Reach the site this tab couldn't open without protection, now and later.
    AllowPlain(TabId),
    /// What the user picks in [`crate::pickers`] (`None`: nothing new), and whether they are
    /// done (`app.rs` tells the page).
    Pick {
        tab: TabId,
        nav: u64,
        node: oxide_html::NodeId,
        value: Option<String>,
        done: bool,
    },
    /// The user's answer to an unresponsive page: stop it, or keep waiting. Routed to the
    /// page's broker by `app.rs`.
    PageHang {
        tab: TabId,
        stop: bool,
    },
    /// A page was laid out (`app.rs` sends its boxes to the page, once per layout).
    PageGeometry {
        tab: TabId,
        nav: u64,
        list: LayoutRef,
    },
    /// A page's scroll position (CSS px), sent to the page when it changes.
    PageScroll {
        tab: TabId,
        nav: u64,
        x: f32,
        y: f32,
    },
    /// A page is shown at a new size (CSS px); `app.rs` tells its broker.
    PageViewport {
        tab: TabId,
        nav: u64,
        width: f32,
        height: f32,
    },
    /// Clear the chosen browsing data (`app.rs` owns the profile and the network).
    ClearData(crate::clear_data::ClearData),
    /// What the user does with a download (`app.rs` has the list).
    Download(crate::downloads::DownloadAction),
    Shield(crate::shield::ShieldAction),
    Update(crate::updates::UpdateAction),
    /// The user goes to an address of theirs: from the history or a bookmark.
    Go {
        url: String,
        new_tab: bool,
    },
    /// Every visit to these addresses is forgotten, or those of a day.
    ForgetVisits(Vec<String>),
    ForgetDay(String),
    Marks(oxide_core::bookmarks::Edit),
    /// Shows a bookmark on their page, to be changed.
    EditMark(i64),
    /// Bookmarks come from a file, or go to one (`app.rs`).
    MarkFile(crate::library::bookmarks::FileAction),
    /// A choice in the menu of a page's link or picture (`app.rs`).
    PageMenu {
        tab: TabId,
        act: crate::page_menu::MenuAction,
    },
    /// The settings page, at a part of it.
    OpenSettings(Section),
    /// What the settings page needs the window for: files, folders, the keyboard.
    Settings(crate::settings_page::SettingsAction),
    /// What to do about tabs a page wanted to open (`app.rs`).
    Popups(crate::popups::PopupAction),
    /// The user says what a site may do (`app.rs`).
    Question(crate::questions::QuestionAction),
    /// The list of passwords at a field, or the question whether to keep one (`app/passwords.rs`).
    Password(crate::passwords::PasswordAction),
    /// A DevTools request that needs the page's renderer or the loader (`app.rs`).
    DevTools(crate::devtools::DevToolsAction),
}

impl Action {
    /// What a page on screen reports each frame, whether it changed or not.
    pub fn is_report(&self) -> bool {
        matches!(self, Self::PageInput { .. } | Self::PageGeometry { .. } | Self::PageScroll { .. } | Self::PageViewport { .. })
    }
}

#[derive(Debug, Default)]
pub struct Perf {
    pub build_ms: f32,
    pub encode_ms: f32,
    presents: Vec<Instant>,
}

impl Perf {
    pub fn record_present(&mut self, now: Instant) {
        self.presents.push(now);
        let cutoff = now - Duration::from_secs(1);
        self.presents.retain(|&t| t > cutoff);
    }

    /// Presented frames in the last second, when continuously animating.
    pub fn fps(&self, now: Instant) -> Option<usize> {
        let recent = self.presents.iter().filter(|&&t| now - t < Duration::from_secs(1)).count();
        (recent > 10).then_some(recent)
    }
}

pub struct Shell {
    /// Nothing of what is done here is to stay.
    pub private: bool,
    pub browser: Browser,
    /// What the user has set. Changes count from the next frame on.
    pub settings: Settings,
    pub settings_page: crate::settings_page::SettingsPage,
    pub history_page: crate::library::history::HistoryPage,
    pub bookmarks_page: crate::library::bookmarks::BookmarksPage,
    /// The list of a folder on the bar with bookmarks.
    pub bar_menu: Option<crate::library::bar::Menu>,
    pub system_theme: ThemeMode,
    theme: std::cell::Cell<Option<(u64, ThemeMode, bool, Theme)>>,
    /// What a button that is pointed at is for, and where it is; and since when.
    pub tip: Option<(String, Option<Command>, oxide_gfx::Rect)>,
    pub tip_since: Option<(String, Instant)>,
    pub popups: crate::popups::Popups,
    pub questions: crate::questions::Questions,
    pub passwords: crate::passwords::Passwords,
    pub passwords_page: crate::library::passwords::PasswordsPage,
    pub zen: bool,
    pub palette: Palette,
    pub page_scroll: HashMap<TabId, f32>,
    /// How far sideways, and how wide a page is.
    pub page_scroll_x: HashMap<TabId, f32>,
    pub page_width: HashMap<TabId, f32>,
    /// Pages that the user can't scroll sideways, though they are wider than the window.
    pub no_bar_x: HashSet<TabId>,
    /// The page of the window's own in front is to give its search field the keyboard.
    pub focus_search: bool,
    /// What the user looks for in pages.
    pub find: crate::find::Find,
    /// How far down a page was when the user left it: it goes there once it is that long.
    pub coming_back: HashMap<TabId, (f32, Instant)>,
    pub page_height: HashMap<TabId, f32>,
    /// Pages that scripts scrolled: they are there at once, without the wheel's animation.
    pub scroll_jumps: std::collections::HashSet<TabId>,
    /// Pages on their way to where a script wants them, smoothly.
    pub scroll_glides: std::collections::HashSet<TabId>,
    /// The user wants less motion.
    pub reduced_motion: bool,
    /// When the user last changed a page's zoom: the window says how large it is for a while.
    pub zoomed: Option<Instant>,
    /// Scroll positions of elements inside pages, and the wheel.
    pub scrolling: crate::scrolling::Scrolling,
    /// Page layouts, cached per tab and viewport width.
    pub layouts: HashMap<TabId, crate::webview::CachedLayout>,
    /// Lays pages out off the UI thread (`None` in tests: layout runs inline).
    pub layout_worker: Option<crate::webview::LayoutWorker>,
    /// Tabs and frames whose page couldn't be painted, with its navigation: they get a
    /// crash page.
    pub failed: Vec<(TabId, u64)>,
    /// Every tab's iframes (nested browsing contexts, see `oxide_core::frames`).
    pub frames: oxide_core::frames::FrameTree,
    /// Where each tab's frames were drawn last frame (on screen, clipped), outermost
    /// first: the wheel goes to the innermost one under the pointer.
    pub frame_rects: HashMap<TabId, Vec<(TabId, oxide_gfx::Rect)>>,
    /// Text selected with the pointer, per tab or frame.
    pub selections: HashMap<TabId, crate::webview::TextSelection>,
    /// The open `<select>` popup, if any.
    pub select: Option<crate::select_popup::SelectPopup>,
    /// The open picker of a colour or date, if any.
    pub picker: Option<crate::pickers::Picker>,
    /// What became of something the user asked for, and since when that is being said.
    pub said: Option<(String, std::time::Instant)>,
    /// What is wrong with a field of the page, if that is being said.
    pub complaint: Option<crate::complaint::Complaint>,
    /// Where each page (tab or frame) was drawn this frame, and its scroll.
    pub views: HashMap<TabId, (oxide_gfx::Rect, (f32, f32))>,
    /// The same for the frame before the one being drawn: what the pointer was aimed at.
    pub drawn: HashMap<TabId, (oxide_gfx::Rect, (f32, f32))>,
    /// The frames in something turned: where on the tab the places of [`Self::views`] are.
    pub turned: HashMap<TabId, oxide_css::transform::Affine>,
    /// Where the tabs in front are, on screen.
    pub panes: Vec<(TabId, oxide_gfx::Rect)>,
    pub list_scroll: f32,
    /// The tab that was brought into view last in the list, and which one it was there.
    pub in_view: Option<(TabId, usize)>,
    pub sidebar_drag: Option<(f32, f32)>,
    pub maximized: bool,
    pub perf: Perf,
    /// macOS keeps native traffic lights in the sidebar's top-left corner.
    pub native_traffic_lights: bool,
    pub clear_data: crate::clear_data::ClearDataSheet,
    pub downloads: crate::downloads::DownloadsPanel,
    pub shield: crate::shield::Shield,
    pub update: crate::updates::UpdateBar,
    /// Where the ad blocker's button is.
    pub shield_button: oxide_gfx::Rect,
    pub page_menu: Option<crate::page_menu::PageMenu>,
    pub arrange: crate::arrange::Arrange,
    pub devtools: crate::devtools::DevTools,
    /// Where panels are over pages: the wheel is for them there.
    pub over: Vec<oxide_gfx::Rect>,
}

impl Shell {
    pub fn new(system_theme: ThemeMode) -> Self {
        Self::with_browser(system_theme, Browser::with_demo_session())
    }

    /// A shell around an existing browser (e.g. one restored from the profile).
    pub fn with_browser(system_theme: ThemeMode, browser: Browser) -> Self {
        Shell {
            private: false,
            browser,
            settings: Settings::default(),
            settings_page: Default::default(),
            history_page: Default::default(),
            bookmarks_page: Default::default(),
            bar_menu: None,
            system_theme,
            theme: Default::default(),
            tip: None,
            tip_since: None,
            popups: Default::default(),
            questions: Default::default(),
            passwords: Default::default(),
            passwords_page: Default::default(),
            zen: false,
            palette: Palette::default(),
            page_scroll: HashMap::new(),
            page_scroll_x: HashMap::new(),
            page_width: HashMap::new(),
            no_bar_x: HashSet::new(),
            focus_search: false,
            find: Default::default(),
            coming_back: HashMap::new(),
            page_height: HashMap::new(),
            scroll_jumps: Default::default(),
            scroll_glides: Default::default(),
            reduced_motion: oxide_core::reduced_motion(),
            zoomed: None,
            scrolling: Default::default(),
            layouts: HashMap::new(),
            layout_worker: None,
            failed: Vec::new(),
            frames: Default::default(),
            frame_rects: HashMap::new(),
            selections: HashMap::new(),
            select: None,
            picker: None,
            complaint: None,
            said: None,
            views: HashMap::new(),
            drawn: HashMap::new(),
            turned: HashMap::new(),
            panes: Vec::new(),
            list_scroll: 0.0,
            in_view: None,
            sidebar_drag: None,
            maximized: false,
            perf: Perf::default(),
            native_traffic_lights: cfg!(target_os = "macos"),
            clear_data: Default::default(),
            downloads: Default::default(),
            shield: Default::default(),
            update: Default::default(),
            shield_button: oxide_gfx::Rect::default(),
            page_menu: None,
            arrange: Default::default(),
            devtools: Default::default(),
            over: Vec::new(),
        }
    }

    pub fn theme(&self) -> Theme {
        let (revision, reduced) = (self.settings.revision(), self.reduced_motion);
        let mode = look::mode(&self.settings, self.system_theme);
        match self.theme.get() {
            Some((r, m, less, t)) if (r, m, less) == (revision, mode, reduced) => t,
            _ => {
                let mut t = look::theme(&self.settings, mode, reduced);
                if self.private {
                    look::private(&mut t);
                }
                self.theme.set(Some((revision, mode, reduced, t)));
                t
            }
        }
    }

    /// What is open as the window starts. `more`: something else will be opened too. `new`: the
    /// window has no tabs of last time, as others that are open have theirs.
    pub fn start(&mut self, more: bool, new: bool) {
        let pages: Vec<String> = match self.settings.get("start.open") {
            "session" if !new => return,
            // (Nobody is told of a private window before the user goes there.)
            _ if self.private => Vec::new(),
            "pages" => self.settings.lines("start.pages").filter_map(oxide_core::as_address).collect(),
            _ => Vec::new(),
        };
        self.browser.forget_tabs();
        let new_tab = self.new_tab_url();
        let shown = self.browser.active_workspace;
        for i in (0..self.browser.workspaces.len()).filter(|i| *i != shown) {
            self.browser.show_something(i, &new_tab);
        }
        for url in &pages {
            self.browser.open_tab(url);
        }
        match self.browser.workspace().tabs.first().map(|t| t.id) {
            Some(first) => self.browser.activate(first),
            None if !more => drop(self.browser.open_tab(&new_tab)),
            None => {}
        }
    }

    /// Opens an address from another program. Nobody knows who wrote it: it is as if a page of
    /// an unknown site led there, which can't act in the user's name, reach Oxide's own pages
    /// or save a file without asking.
    pub fn open_link(&mut self, url: &oxide_net::Url) {
        self.browser.open_tab_for(url.as_str(), Some(String::new()));
        self.palette.hide();
    }

    pub fn sidebar_open(&self) -> bool {
        self.settings.bool("layout.side-open")
    }

    /// The site of a tab, or of the tab a frame is in, if it is one that can have settings
    /// of its own.
    pub fn site_of(&self, tab: TabId) -> Option<String> {
        let url = oxide_net::Url::parse(self.browser.tab_any(self.frames.root_of(tab))?.url()).ok()?;
        let site = matches!(url.scheme(), "http" | "https").then(|| oxide_net::cookies::site_of(&url))?;
        crate::settings::is_site(&site).then_some(site)
    }

    /// How much larger than usual a tab's page is shown.
    pub fn zoom_of(&self, tab: TabId) -> f32 {
        if self.browser.tab_any(self.frames.root_of(tab)).is_none_or(|t| t.is_internal()) {
            return 1.0;
        }
        let percent = match self.site_of(tab) {
            Some(site) => self.settings.for_site(&site, "zoom").parse().unwrap_or(100.0),
            None => self.settings.number("page.zoom"),
        };
        (percent / 100.0f32).clamp(0.3, 5.0)
    }

    /// Makes the page of the active tab larger (1) or smaller (-1), or as usual (0).
    pub fn zoom(&mut self, by: i32) {
        const STEPS: [f32; 16] = [30.0, 50.0, 67.0, 75.0, 80.0, 90.0, 100.0, 110.0, 125.0, 150.0, 175.0, 200.0, 250.0, 300.0, 400.0, 500.0];
        let Some(tab) = self.browser.active_tab().filter(|t| !t.is_internal()).map(|t| t.id) else { return };
        let now = self.zoom_of(tab) * 100.0;
        let usual = self.settings.number("page.zoom");
        let to = match by {
            0 => usual,
            1.. => STEPS.into_iter().find(|s| *s > now + 0.5).unwrap_or(500.0),
            _ => STEPS.into_iter().rev().find(|s| *s < now - 0.5).unwrap_or(30.0),
        };
        match self.site_of(tab) {
            Some(site) => {
                let own = crate::settings::number(to);
                self.settings.set_site(&site, "zoom", (to != usual).then_some(own.as_str()));
            }
            // (A page without a site, like a file: there is only one zoom for those.)
            None if by != 0 => drop(self.settings.set("page.zoom", &crate::settings::number(to))),
            None => self.settings.reset("page.zoom"),
        }
        self.zoomed = Some(Instant::now());
    }

    /// The page a new tab starts with.
    pub fn new_tab_url(&self) -> String {
        match self.settings.get("newtab.page") {
            "blank" => "oxide://blank".into(),
            _ if self.private => "oxide://newtab".into(),
            "own" => oxide_core::as_address(self.settings.get("newtab.address")).unwrap_or_else(|| "oxide://newtab".into()),
            _ => "oxide://newtab".into(),
        }
    }

    fn home_url(&self) -> String {
        oxide_core::as_address(self.settings.get("home.address")).unwrap_or_else(|| "oxide://newtab".into())
    }

    /// What was typed on the command line or in the address field, as an address.
    pub fn typed(&self, input: &str) -> String {
        engines::typed(&self.settings, input).url()
    }

    fn toggle_bookmark(&mut self) {
        use oxide_core::bookmarks::{BAR, Edit, OTHER};
        if let Some(t) = self.browser.active_tab() {
            let (url, title) = (t.url().to_string(), t.title.clone());
            let parent = if self.settings.get("bookmarks.folder") == "other" { OTHER } else { BAR };
            let edit = if self.is_bookmarked() { Edit::Remove(url) } else { Edit::Add { parent, at: None, url, title } };
            self.edit_bookmarks(edit);
        }
    }

    pub fn is_bookmarked(&self) -> bool {
        self.browser.active_tab().is_some_and(|t| self.browser.is_bookmarked(t.url()))
    }

    pub fn edit_bookmarks(&mut self, edit: oxide_core::bookmarks::Edit) -> bool {
        self.bookmarks_page.changed();
        self.browser.edit_bookmarks(edit)
    }

    /// Takes in the bookmarks of a file.
    pub fn import_bookmarks(&mut self, read: oxide_core::bookmark_file::Read) {
        let before = self.browser.bookmarks.links().count();
        if read.links > 0 {
            self.edit_bookmarks(oxide_core::bookmarks::Edit::Import { title: "Imported".into(), items: read.items });
        }
        let came = self.browser.bookmarks.links().count() - before;
        self.bookmarks_page.imported(came, read.skipped + (read.links - read.links.min(came)));
    }

    /// Whether the search field of the window's own page in `tab` is to get the keyboard now.
    pub fn takes_search(&mut self, tab: TabId) -> bool {
        self.browser.workspace().active == Some(tab) && std::mem::take(&mut self.focus_search)
    }

    /// The navigation and page shown in a tab or frame.
    /// Opens a tab for what was typed where Oxide was started from; what another program
    /// opens is asked about instead.
    pub fn open_typed(&mut self, url: &str) {
        if oxide_core::external::external(url).is_none() {
            self.browser.open_tab(url);
            return;
        }
        // (The question needs a tab to be over: a window may start with none.)
        let tab = match self.browser.active_tab().map(|t| t.id) {
            Some(tab) => tab,
            None => {
                let new_tab = self.new_tab_url();
                self.browser.open_tab(&new_tab)
            }
        };
        crate::questions::own_link(self, tab, String::new(), url);
    }

    pub fn page_of(&self, id: TabId) -> Option<(u64, std::sync::Arc<oxide_core::page::Page>)> {
        if let Some(f) = self.frames.get(id) {
            return f.page().map(|p| (f.nav, p.clone()));
        }
        // In any workspace: a page goes on while the user looks at another one.
        let tab = self.browser.tab_any(id)?;
        match &tab.load {
            oxide_core::LoadState::Loaded(p) => Some((tab.nav, p.clone())),
            _ => None,
        }
    }

    /// Where a place on the tab is among those in a page's view.
    pub fn in_view(&self, page: TabId, m: oxide_gfx::Point) -> oxide_gfx::Point {
        let back = self.turned.get(&page).and_then(|t| t.undone());
        back.map_or(m, |b| {
            let (x, y) = b.point((m.x, m.y));
            oxide_gfx::Point::new(x, y)
        })
    }

    /// Where something in a page's view is on the tab.
    pub fn on_tab(&self, page: TabId, r: oxide_gfx::Rect) -> oxide_gfx::Rect {
        self.turned.get(&page).map_or(r, |t| crate::ui::mapped(t, r))
    }

    /// Calls `f` with the layout and the scroll positions `id` was last drawn with.
    pub fn with_scrolled<R>(&self, id: TabId, f: impl FnOnce(&oxide_layout::DisplayList, &oxide_layout::Scrolled<'_>) -> R) -> Option<R> {
        let (view, scroll) = *self.views.get(&id)?;
        let at = self.scrolling.positions(id, self.page_of(id)?.0);
        let of = |n| at.get(&n).copied().unwrap_or_default();
        let s = oxide_layout::Scrolled { page: scroll, viewport: (view.w, view.h), of: &of };
        Some(f(&self.layouts.get(&id)?.list, &s))
    }

    /// Applies an action; returns a window action for the event loop if one is needed.
    pub fn apply(&mut self, action: Action, now: Instant) -> Option<WindowAction> {
        let active = self.browser.workspace().active;
        match action {
            Action::Run(cmd) => return self.run(cmd, now),
            Action::Activate(id) => self.browser.activate(id),
            Action::Close(id) => self.browser.close_tab(id),
            Action::ToggleMute(id) => {
                if let Some(t) = self.browser.tab_mut(id) {
                    t.muted = !t.muted;
                }
            }
            Action::ToggleGroup(g) => self.browser.toggle_group(g),
            Action::Arrange(what) => crate::arrange::apply(self, what),
            Action::OpenPalette(prefill, target) => {
                self.palette.show(prefill.as_deref(), target, now);
            }
            Action::ClosePalette => self.palette.hide(),
            Action::Palette(pa) => {
                self.palette.hide();
                match pa {
                    PaletteAction::SwitchTab(id) => self.browser.activate(id),
                    PaletteAction::Run(cmd) => return self.run(cmd, now),
                    PaletteAction::Setting(key) => {
                        if let Some(d) = crate::settings::find(key) {
                            self.open_settings(d.section);
                            self.settings_page.find(&d.title);
                        }
                    }
                    PaletteAction::Open(url) => match (self.palette.target, active) {
                        (_, Some(id)) if oxide_core::external::external(&url).is_some() => {
                            crate::questions::own_link(self, id, String::new(), &url);
                        }
                        (Target::CurrentTab, Some(id)) => self.browser.navigate(id, &url),
                        _ => {
                            self.browser.open_tab(&url);
                        }
                    },
                }
            }
            Action::Window(w) => return Some(w),
            // Routed by `app.rs` before reaching the shell.
            Action::PageClick { .. }
            | Action::PageInput { .. }
            | Action::PageHang { .. }
            | Action::PageViewport { .. }
            | Action::PageGeometry { .. }
            | Action::PageScroll { .. }
            | Action::ClearData(_)
            | Action::SelectOption { .. }
            | Action::Download(_)
            | Action::MarkFile(_)
            | Action::Shield(_)
            | Action::Update(_)
            | Action::Settings(_)
            | Action::Popups(_)
            | Action::Question(_)
            | Action::Password(_)
            | Action::AllowPlain(_)
            | Action::PageMenu { .. }
            | Action::DevTools(_) => {}
            Action::OpenSelect { tab, node } => {
                self.select = self.page_of(tab).and_then(|(nav, p)| crate::select_popup::open(&p, (tab, nav), node));
            }
            Action::CloseSelect => self.select = None,
            Action::Pick { done, .. } => {
                if done {
                    self.picker = None;
                }
            }
            Action::Navigate { tab, url, new_tab } if oxide_core::external::external(&url).is_some() => {
                // (No empty tab for it: the question is over the page the link is in.)
                let _ = new_tab;
                // (Of a page that has no address of its own, `data:` for one, nobody could
                // say whose link it is: it is nobody's.)
                let site = self.page_of(tab).and_then(|(_, p)| p.principal.named_by().map(oxide_net::cookies::site_of));
                if let Some(site) = site {
                    crate::questions::own_link(self, tab, site, &url);
                }
            }
            Action::Go { url, .. } if oxide_core::external::external(&url).is_some() => {
                self.bar_menu = None;
                if let Some(tab) = active {
                    crate::questions::own_link(self, tab, String::new(), &url);
                }
            }
            Action::Navigate { tab, url, new_tab } => {
                // A link of that page.
                let by = Some(self.page_of(tab).map(|(_, p)| p.site()).unwrap_or_default());
                if new_tab {
                    self.browser.open_tab_for(&url, by);
                } else {
                    self.browser.navigate_with(tab, &url, None, by);
                    self.page_scroll.remove(&tab);
                }
            }
            Action::OpenSettings(section) => self.open_settings(section),
            Action::Go { url, new_tab } => {
                self.bar_menu = None;
                match active.filter(|_| !new_tab) {
                    Some(id) => {
                        self.browser.navigate(id, &url);
                        self.page_scroll.remove(&id);
                    }
                    None => drop(self.browser.open_tab(&url)),
                }
            }
            Action::ForgetVisits(urls) => {
                self.browser.forget_visits(urls);
                self.history_page.changed();
            }
            Action::ForgetDay(day) => {
                // (With a profile, that says what is left.)
                if self.history_page.finder.is_none() {
                    let wanted = oxide_core::past::Wanted { most: usize::MAX, ..Default::default() };
                    let found = oxide_core::past::in_memory(&self.browser.history, &wanted);
                    let of_day = found.visits.into_iter().filter(|v| v.day == day).map(|v| v.url);
                    self.browser.forget_visits(of_day.collect());
                }
                self.browser.forget_day(day);
                self.history_page.changed();
            }
            Action::Marks(edit) => drop(self.edit_bookmarks(edit)),
            Action::EditMark(id) => {
                self.bookmarks_page.edit(&self.browser.bookmarks, id);
                self.open_internal("oxide://bookmarks");
            }
            Action::SidebarWidth(w) => {
                let s = crate::tokens::Sizes::DEFAULT;
                let w = Spacing::snap(w.clamp(s.sidebar_min, s.sidebar_max));
                self.settings.set("layout.side-width", &crate::settings::number(w));
            }
        }
        self.palette.invalidate();
        None
    }

    /// A page asks for the list of a `<select>` of its own. Only one that is on screen gets
    /// it, as there is a single list: another tab's would close it.
    pub fn open_select_for_page(&mut self, tab: TabId, nav: u64, node: oxide_html::NodeId) -> bool {
        let current = self.on_screen(tab, nav) && self.picker.is_none();
        if current {
            self.apply(Action::OpenSelect { tab, node }, Instant::now());
        }
        current
    }

    /// The lines around the caret in the focused text field of a page, as they are shown.
    pub fn rows_at_caret(&self, tab: TabId) -> Option<(oxide_html::NodeId, Vec<oxide_core::script::FieldRow>)> {
        const AROUND: usize = 32;
        let (_, page) = self.page_of(tab)?;
        let node = page.form.focus?;
        self.with_scrolled(tab, |l, _| {
            let lines = &l.field(node)?.lines;
            let at = lines.iter().rposition(|l| l.start <= page.form.caret).unwrap_or(0);
            let near = &lines[at.saturating_sub(AROUND)..(at + AROUND).min(lines.len())];
            let row = |l: &oxide_layout::display::FieldLine| oxide_core::script::FieldRow {
                start: l.start,
                xs: l.xs.iter().map(|x| l.x + x).collect(),
            };
            Some((node, near.iter().map(row).collect()))
        })
        .flatten()
    }

    /// Whether a tab, or the one a frame is in, is in front.
    pub fn in_front(&self, tab: TabId) -> bool {
        let root = self.frames.root_of(tab);
        let ws = self.browser.workspace();
        ws.active == Some(root) || ws.split == Some(root)
    }

    /// Whether the page of `tab` (or of a frame) at its navigation `nav` is to be seen.
    pub fn on_screen(&self, tab: TabId, nav: u64) -> bool {
        self.in_front(tab) && self.page_of(tab).is_some_and(|(n, _)| n == nav)
    }

    /// The page that keys go to: that of the tab in use, or the frame in it that was clicked last
    /// (`clicked`). (The other half of a split view is in use once it is clicked.)
    pub fn key_target(&self, clicked: Option<TabId>) -> Option<TabId> {
        let active = self.browser.workspace().active;
        let there =
            |t: &TabId| active == Some(self.frames.root_of(*t)) && (!oxide_core::frames::is_frame(*t) || self.frames.get(*t).is_some());
        clicked.filter(there).or_else(|| self.browser.active_tab().map(|t| t.id))
    }

    /// The same for the picker of a colour or date. There is one at a time.
    pub fn open_picker_for_page(&mut self, tab: TabId, nav: u64, node: oxide_html::NodeId, at: oxide_gfx::Point) -> bool {
        if !self.on_screen(tab, nav) || self.picker.is_some() || self.select.is_some() {
            return false;
        }
        self.picker = crate::pickers::open(self, tab, node, at);
        self.picker.is_some()
    }

    /// Takes pages and frames to the entries of theirs that the user went to.
    pub fn follow_history(&mut self, loader: &mut oxide_core::loader::Loader) {
        let frames = &self.frames;
        self.browser.keep_frame_steps(|f| frames.get(f).is_some());
        for (tab, entry) in self.browser.take_traversals() {
            loader.send(tab, oxide_core::script::HostMsg::Traverse(entry));
        }
        for (frame, place) in self.browser.take_frame_moves() {
            let browser = &self.browser;
            self.frames.go_to(frame, place, loader, &|t| browser.tab_any(t).and_then(|t| Some((t.nav, t.page()?.clone()))));
        }
    }

    /// A tab starts to load a page the user was at `y` of before (0 for a new one).
    pub fn come_back_to(&mut self, tab: TabId, y: f32) {
        self.scroll_glides.remove(&tab);
        self.page_scroll.remove(&tab);
        self.page_scroll_x.remove(&tab);
        self.page_width.remove(&tab);
        self.no_bar_x.remove(&tab);
        self.scroll_jumps.insert(tab);
        if y > 0.0 {
            self.coming_back.insert(tab, (y, Instant::now()));
        } else {
            self.coming_back.remove(&tab);
        }
    }

    pub fn run(&mut self, cmd: Command, now: Instant) -> Option<WindowAction> {
        let active = self.browser.workspace().active;
        match cmd {
            Command::NewTab if self.settings.get("newtab.how") == "page" => {
                let url = self.new_tab_url();
                self.browser.open_tab(&url);
            }
            Command::NewTab | Command::Palette => self.palette.show(None, Target::NewTab, now),
            Command::Settings => self.open_settings(self.settings_page.section),
            Command::Home => {
                let url = self.home_url();
                match active {
                    Some(id) => self.browser.navigate(id, &url),
                    None => drop(self.browser.open_tab(&url)),
                }
            }
            Command::ToggleBookmark => self.toggle_bookmark(),
            Command::ZoomIn => self.zoom(1),
            Command::ZoomOut => self.zoom(-1),
            Command::ZoomReset => self.zoom(0),
            Command::SavePage => return Some(WindowAction::SavePage),
            Command::Find => self.find_in_page(),
            Command::FindNext | Command::FindPrev => {
                if let Some(id) = active {
                    self.find.step(id, if cmd == Command::FindNext { 1 } else { -1 }, self.settings.bool("find.case"));
                }
            }
            Command::History | Command::Bookmarks | Command::Passwords => {
                self.open_internal(match cmd {
                    Command::History => "oxide://history",
                    Command::Bookmarks => "oxide://bookmarks",
                    _ => "oxide://passwords",
                });
                self.focus_search = true;
            }
            Command::FillPassword => return Some(WindowAction::FillPassword),
            Command::ToggleBookmarksBar => {
                let on = self.settings.bool("layout.bookmarks");
                self.settings.set("layout.bookmarks", if on { "0" } else { "1" });
            }
            Command::NewWindow => return Some(WindowAction::New),
            Command::NewPrivateWindow => return Some(WindowAction::NewPrivate),
            Command::CloseAllWindows => return Some(WindowAction::CloseAll),
            Command::OpenAddress => {
                let url = self.browser.active_tab().map(|t| t.url().to_string());
                self.palette.show(url.as_deref(), Target::CurrentTab, now);
            }
            Command::CloseTab => {
                if let Some(id) = active {
                    self.browser.close_tab(id);
                }
            }
            Command::ReopenTab => drop(self.browser.reopen_closed()),
            Command::Reload => {
                if let Some(id) = active {
                    self.browser.reload(id);
                }
            }
            Command::Back => {
                if let Some(id) = active {
                    self.browser.go_back(id);
                }
            }
            Command::Forward => {
                if let Some(id) = active {
                    self.browser.go_forward(id);
                }
            }
            Command::DuplicateTab => {
                if let Some(id) = active {
                    self.browser.duplicate(id);
                }
            }
            Command::SleepTab => {
                if let Some(id) = active {
                    self.browser.put_to_sleep(id);
                }
            }
            Command::NextTab | Command::PrevTab => {
                let ws = self.browser.workspace();
                // (Not into folded groups.)
                let tabs: Vec<TabId> = ws.tabs.iter().filter(|t| ws.is_shown(t)).map(|t| t.id).collect();
                let n = tabs.len();
                if n > 0 {
                    let i = active.and_then(|a| tabs.iter().position(|t| *t == a)).unwrap_or(0);
                    self.browser.activate(tabs[if cmd == Command::NextTab { (i + 1) % n } else { (i + n - 1) % n }]);
                }
            }
            Command::TabMenu
            | Command::PinTab
            | Command::GroupTab
            | Command::CloseOtherTabs
            | Command::MoveTabUp
            | Command::MoveTabDown
            | Command::NewWorkspace
            | Command::RenameWorkspace
            | Command::RemoveWorkspace => {
                use crate::arrange::{Do, Of};
                let here = self.browser.active_workspace;
                let what = match (cmd, active) {
                    (Command::NewWorkspace, _) => Do::AddWorkspace,
                    (Command::RenameWorkspace, _) => Do::Name(Of::Workspace(here)),
                    (Command::RemoveWorkspace, _) => Do::AskRemove(here),
                    (Command::TabMenu, Some(t)) => Do::Menu(Of::Tab(t), None),
                    (Command::PinTab, Some(t)) => Do::Pin(t, !self.browser.is_essential(t)),
                    (Command::GroupTab, Some(t)) => Do::NewGroup(t),
                    (Command::CloseOtherTabs, Some(t)) => Do::CloseOthers(t),
                    (_, Some(t)) => Do::Nudge(t, cmd == Command::MoveTabDown),
                    (_, None) => return None,
                };
                crate::arrange::apply(self, what);
            }
            Command::ToggleMute => {
                if let Some(t) = active.and_then(|id| self.browser.tab_mut(id)) {
                    t.muted = !t.muted;
                }
            }
            Command::ToggleSidebar => {
                let show = self.zen || !self.sidebar_open();
                let was_zen = std::mem::take(&mut self.zen);
                self.settings.set("layout.side-open", if show { "1" } else { "0" });
                if was_zen {
                    return Some(WindowAction::ToggleFullscreen);
                }
            }
            Command::ToggleZen => {
                self.zen = !self.zen;
                return Some(WindowAction::ToggleFullscreen);
            }
            Command::ToggleSplit => self.browser.toggle_split(),
            Command::ToggleTheme => {
                let cur = self.theme().mode;
                self.settings.set("look.mode", if cur == ThemeMode::Dark { "light" } else { "dark" });
            }
            Command::FollowSystemTheme => self.settings.reset("look.mode"),
            Command::OpenDesignSystem => self.open_internal("oxide://tokens"),
            Command::About => self.open_internal("oxide://about"),
            Command::ClearBrowsingData => self.clear_data.open = true,
            Command::CheckForUpdates => {
                (self.update.asked, self.update.problem) = (true, None);
                if let Some(u) = &self.update.updates {
                    u.look();
                }
            }
            Command::AdBlocker => self.shield.open = !self.shield.open,
            Command::Downloads => self.downloads.open = !self.downloads.open,
            Command::ToggleDevTools => self.devtools.toggle(),
            Command::PickElement => self.devtools.toggle_picker(),
            Command::SwitchWorkspace(i) => {
                self.browser.switch_workspace(i);
                self.list_scroll = 0.0;
            }
        }
        self.palette.invalidate();
        None
    }

    /// Shows a part of the settings, in the tab that has them if there is one.
    pub fn open_settings(&mut self, section: Section) {
        self.settings_page.show(section);
        self.settings_page.start = true;
        let open = self.browser.workspace().tabs.iter().find(|t| t.url().starts_with("oxide://settings")).map(|t| t.id);
        match open {
            Some(id) => {
                self.page_scroll.remove(&id);
                self.browser.activate(id);
            }
            None => drop(self.browser.open_tab("oxide://settings")),
        }
    }

    /// Opens the bar that looks for text, with what is selected.
    fn find_in_page(&mut self) {
        let Some(id) = self.browser.workspace().active else { return };
        // Those of the window's own pages that have much in them have a field for it.
        if let Some(url) = self.browser.tab(id).filter(|t| t.is_internal()).map(|t| t.url()) {
            self.focus_search =
                ["oxide://history", "oxide://bookmarks", "oxide://passwords", "oxide://settings"].iter().any(|p| url.starts_with(p));
            return;
        }
        // (In one of its frames or the page itself.)
        let of = |t: &TabId| self.selections.get(t)?.text(&self.layouts.get(t)?.list, &self.page_of(*t)?.1);
        let inside = self.frames.all().map(|f| f.id).filter(|f| self.frames.within(*f, id));
        let selected = std::iter::once(id).chain(inside).find_map(|t| of(&t));
        let selected = selected.map(|t| t.trim().to_string()).filter(|t| !t.is_empty() && t.chars().count() <= 200 && !t.contains('\n'));
        self.find.open(id, selected, self.settings.bool("find.case"));
    }

    fn open_internal(&mut self, url: &str) {
        let existing = self.browser.workspace().tabs.iter().find(|t| t.url() == url).map(|t| t.id);
        match existing {
            Some(id) => self.browser.activate(id),
            None => {
                self.browser.open_tab(url);
            }
        }
    }
}

/// A page's display list, compared by identity (one per layout).
#[derive(Clone)]
pub struct LayoutRef(pub std::sync::Arc<oxide_layout::display::DisplayList>);

impl PartialEq for LayoutRef {
    fn eq(&self, other: &Self) -> bool {
        std::sync::Arc::ptr_eq(&self.0, &other.0)
    }
}

impl std::fmt::Debug for LayoutRef {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "LayoutRef({} items)", self.0.items.len())
    }
}
