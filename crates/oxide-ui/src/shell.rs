//! Browser-window state that is not part of the browser model: layout, appearance,
//! palette and scroll positions. Applies [`Action`]s produced by the chrome.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use oxide_core::{Browser, GroupId, TabId};

use crate::commands::Command;
use crate::palette::{Palette, PaletteAction, Target};
use crate::tokens::{Spacing, Theme, ThemeMode};

/// Things the window itself must do; handled by the event loop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowAction {
    Minimize,
    ToggleMaximize,
    Close,
    ToggleFullscreen,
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
}

/// Everything the chrome can ask for. Collected during a frame, applied after it.
#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    Run(Command),
    Activate(TabId),
    Close(TabId),
    ToggleMute(TabId),
    ToggleGroup(GroupId),
    ToggleBookmark,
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
        node: oxide_html::NodeId,
        index: usize,
    },
    CloseSelect,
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
    /// A choice in the menu of a page's link or picture (`app.rs`).
    PageMenu {
        tab: TabId,
        act: crate::page_menu::MenuAction,
    },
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
    pub browser: Browser,
    pub theme_override: Option<ThemeMode>,
    pub system_theme: ThemeMode,
    pub sidebar_open: bool,
    pub sidebar_width: f32,
    pub zen: bool,
    pub palette: Palette,
    pub page_scroll: HashMap<TabId, f32>,
    /// How far down a page was when the user left it: it goes there once it is that long.
    pub coming_back: HashMap<TabId, (f32, Instant)>,
    pub page_height: HashMap<TabId, f32>,
    /// Pages that scripts scrolled: they are there at once, without the wheel's animation.
    pub scroll_jumps: std::collections::HashSet<TabId>,
    /// The user wants less motion.
    pub reduced_motion: bool,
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
    /// Where each page (tab or frame) was drawn this frame, and its scroll.
    pub views: HashMap<TabId, (oxide_gfx::Rect, f32)>,
    /// The same for the frame before the one being drawn: what the pointer was aimed at.
    pub drawn: HashMap<TabId, (oxide_gfx::Rect, f32)>,
    pub list_scroll: f32,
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
    pub devtools: crate::devtools::DevTools,
}

impl Shell {
    pub fn new(system_theme: ThemeMode) -> Self {
        Self::with_browser(system_theme, Browser::with_demo_session())
    }

    /// A shell around an existing browser (e.g. one restored from the profile).
    pub fn with_browser(system_theme: ThemeMode, browser: Browser) -> Self {
        Shell {
            browser,
            theme_override: None,
            system_theme,
            sidebar_open: true,
            sidebar_width: crate::tokens::Sizes::DEFAULT.sidebar_default,
            zen: false,
            palette: Palette::default(),
            page_scroll: HashMap::new(),
            coming_back: HashMap::new(),
            page_height: HashMap::new(),
            scroll_jumps: Default::default(),
            reduced_motion: oxide_core::reduced_motion(),
            scrolling: Default::default(),
            layouts: HashMap::new(),
            layout_worker: None,
            failed: Vec::new(),
            frames: Default::default(),
            frame_rects: HashMap::new(),
            selections: HashMap::new(),
            select: None,
            views: HashMap::new(),
            drawn: HashMap::new(),
            list_scroll: 0.0,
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
            devtools: Default::default(),
        }
    }

    pub fn theme(&self) -> Theme {
        Theme::new(self.theme_override.unwrap_or(self.system_theme))
    }

    pub fn is_bookmarked(&self) -> bool {
        self.browser.active_tab().is_some_and(|t| self.browser.bookmarks.iter().any(|b| b.url == t.url()))
    }

    /// Applies an action; returns a window action for the event loop if one is needed.
    /// The navigation and page shown in a tab or frame.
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

    /// Calls `f` with the layout and the scroll positions `id` was last drawn with.
    pub fn with_scrolled<R>(&self, id: TabId, f: impl FnOnce(&oxide_layout::DisplayList, &oxide_layout::Scrolled<'_>) -> R) -> Option<R> {
        let (view, scroll) = *self.views.get(&id)?;
        let at = self.scrolling.positions(id, self.page_of(id)?.0);
        let of = |n| at.get(&n).copied().unwrap_or_default();
        let s = oxide_layout::Scrolled { page: (0.0, scroll), viewport: (view.w, view.h), of: &of };
        Some(f(&self.layouts.get(&id)?.list, &s))
    }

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
            Action::ToggleBookmark => {
                if let Some(t) = self.browser.active_tab() {
                    let (url, title) = (t.url().to_string(), t.title.clone());
                    let on = !self.is_bookmarked();
                    self.browser.set_bookmark(&url, &title, on);
                }
            }
            Action::OpenPalette(prefill, target) => {
                self.palette.show(prefill.as_deref(), target, now);
            }
            Action::ClosePalette => self.palette.hide(),
            Action::Palette(pa) => {
                self.palette.hide();
                match pa {
                    PaletteAction::SwitchTab(id) => self.browser.activate(id),
                    PaletteAction::Run(cmd) => return self.run(cmd, now),
                    PaletteAction::Open(url) => match (self.palette.target, active) {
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
            | Action::Shield(_)
            | Action::Update(_)
            | Action::PageMenu { .. }
            | Action::DevTools(_) => {}
            Action::OpenSelect { tab, node } => {
                self.select = self.page_of(tab).and_then(|(_, p)| crate::select_popup::open(&p, tab, node));
            }
            Action::CloseSelect => self.select = None,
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
            Action::SidebarWidth(w) => {
                let s = crate::tokens::Sizes::DEFAULT;
                self.sidebar_width = Spacing::snap(w.clamp(s.sidebar_min, s.sidebar_max));
            }
        }
        self.palette.invalidate();
        None
    }

    /// A page asks for the list of a `<select>` of its own. Only one that is on screen gets
    /// it, as there is a single list: another tab's would close it.
    pub fn open_select_for_page(&mut self, tab: TabId, nav: u64, node: oxide_html::NodeId) -> bool {
        let root = self.frames.get(tab).map_or(tab, |f| f.root);
        let ws = self.browser.workspace();
        let shown = ws.active == Some(root) || ws.split == Some(root);
        let current = shown && self.page_of(tab).is_some_and(|(n, _)| n == nav);
        if current {
            self.apply(Action::OpenSelect { tab, node }, Instant::now());
        }
        current
    }

    /// A tab starts to load a page the user was at `y` of before (0 for a new one).
    pub fn come_back_to(&mut self, tab: TabId, y: f32) {
        self.page_scroll.remove(&tab);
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
            Command::NewTab => self.palette.show(None, Target::NewTab, now),
            Command::OpenAddress => {
                let url = self.browser.active_tab().map(|t| t.url().to_string());
                self.palette.show(url.as_deref(), Target::CurrentTab, now);
            }
            Command::CloseTab => {
                if let Some(id) = active {
                    self.browser.close_tab(id);
                }
            }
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
            Command::NextTab | Command::PrevTab => {
                let ws = self.browser.workspace();
                let n = ws.tabs.len();
                if n > 0 {
                    let i = active.and_then(|a| ws.tabs.iter().position(|t| t.id == a)).unwrap_or(0);
                    let j = if cmd == Command::NextTab { (i + 1) % n } else { (i + n - 1) % n };
                    let id = ws.tabs[j].id;
                    self.browser.activate(id);
                }
            }
            Command::ToggleMute => {
                if let Some(t) = active.and_then(|id| self.browser.tab_mut(id)) {
                    t.muted = !t.muted;
                }
            }
            Command::ToggleSidebar => {
                if self.zen {
                    self.zen = false;
                    self.sidebar_open = true;
                } else {
                    self.sidebar_open = !self.sidebar_open;
                }
            }
            Command::ToggleZen => {
                self.zen = !self.zen;
                return Some(WindowAction::ToggleFullscreen);
            }
            Command::ToggleSplit => self.browser.toggle_split(),
            Command::ToggleTheme => {
                let cur = self.theme().mode;
                self.theme_override = Some(if cur == ThemeMode::Dark { ThemeMode::Light } else { ThemeMode::Dark });
            }
            Command::FollowSystemTheme => self.theme_override = None,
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
