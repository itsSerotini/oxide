//! Window, event loop and frame scheduling.
//!
//! Frames are rendered on demand: input, an in-flight animation, a page load or the
//! palette caret schedule the next one; an idle browser draws nothing.

mod fit;
mod passwords;
mod prefs;

use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::Result;
use oxide_core::Browser;
use oxide_core::TabId;
use oxide_core::loader::Loader;
use oxide_core::profile::Profile;
use oxide_core::windows::{Place, Start, Word};
use oxide_gfx::{Gfx, Point, Rect, Scene};
use oxide_setup::start;
use winit::application::ApplicationHandler;
use winit::dpi::{LogicalSize, PhysicalPosition, PhysicalSize};
use winit::event::{ElementState, KeyEvent, MouseButton, MouseScrollDelta, StartCause, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy};
use winit::keyboard::{Key, ModifiersState, NamedKey, NativeKeyCode, PhysicalKey};
use winit::window::{CursorIcon, Fullscreen, ResizeDirection, Window, WindowId};

pub(crate) use prefs::write_new;

use crate::capture::{Capture, Coords};
use crate::chrome;
use crate::commands::Command;
use crate::settings::keys::{self, Chord};
use crate::settings::{Settings, look};
use crate::shell::{Action, PageEvent, Shell, WindowAction};
use crate::tokens::{Sizes, ThemeMode};
use crate::ui::{CursorKind, EditKey, Input, Ui, UiOutcome, UiState};

/// Opens the browser window and runs until it closes.
pub fn run() -> Result<()> {
    run_with(Vec::new())
}

/// Like [`run`], opening each of `urls` (omnibox input is accepted) in a new tab.
pub fn run_with(urls: Vec<String>) -> Result<()> {
    run_with_options(Opening { typed: urls, ..Opening::default() })
}

/// What a window starts with.
#[derive(Debug, Default)]
pub struct Opening {
    /// What the user typed on the command line.
    pub typed: Vec<String>,
    /// An address that another program opens ([`oxide_core::windows::link_from_outside`]).
    pub link: Option<oxide_net::Url>,
    /// The window of last time that this one is again.
    pub again: Option<i64>,
    /// DevTools are open (`oxide --devtools`).
    pub devtools: bool,
    /// Nothing of the window is to stay (`oxide --private`).
    pub private: bool,
}

/// Like [`run_with`], with all there is to choose. A link of another program goes to a window
/// that is open, if there is one.
pub fn run_with_options(opening: Opening) -> Result<()> {
    if let Some(url) = &opening.link
        && let Some(dir) = Profile::default_dir()
    {
        match Profile::open(&dir).and_then(|mut p| p.hand_over(url)) {
            Ok(true) => return Ok(()),
            Ok(false) => {}
            Err(e) => tracing::warn!(error = %e, "couldn't look for an open window"),
        }
    }
    let event_loop = EventLoop::<Wake>::with_user_event().build()?;
    let mut app = App { win: None, error: None, proxy: event_loop.create_proxy(), opening };
    event_loop.run_app(&mut app)?;
    match app.error.take() {
        Some(e) => Err(e),
        None => Ok(()),
    }
}

/// Sent from network threads when a page load reports progress or finishes.
#[derive(Debug, Clone, Copy)]
pub struct Wake;

struct App {
    win: Option<WindowState>,
    error: Option<anyhow::Error>,
    proxy: EventLoopProxy<Wake>,
    opening: Opening,
}

/// A window to start.
enum Another {
    New,
    /// One of last time.
    Again(i64),
    Private,
}

/// Where tabs are to go.
#[derive(Debug, Clone, Copy)]
enum WindowFor {
    New,
    Other,
    /// Let go over the window of this process, at this place of the screen.
    At(u32, i32, i32),
}

/// The process whose window is under the pointer, and where the pointer is.
fn under_pointer() -> Option<(u32, i32, i32)> {
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::POINT;
        use windows_sys::Win32::UI::WindowsAndMessaging::{GA_ROOT, GetAncestor, GetCursorPos, GetWindowThreadProcessId, WindowFromPoint};
        let mut at = POINT { x: 0, y: 0 };
        // SAFETY: a place to write to, and handles that are only asked about.
        unsafe {
            if GetCursorPos(&mut at) == 0 {
                return None;
            }
            let window = WindowFromPoint(at);
            let mut pid = 0;
            if !window.is_null() {
                GetWindowThreadProcessId(GetAncestor(window, GA_ROOT), &mut pid);
            }
            Some((pid, at.x, at.y))
        }
    }
    #[cfg(not(windows))]
    None
}

/// False if it couldn't be started.
fn open_window(which: Another) -> bool {
    let run = || {
        let mut c = std::process::Command::new(std::env::current_exe()?);
        let name = match which {
            Another::New => "0".to_string(),
            Another::Again(id) => id.to_string(),
            Another::Private => "private".into(),
        };
        match which {
            Another::New => {}
            Another::Again(_) => drop(c.args(["--window", &name])),
            Another::Private => drop(c.arg("--private")),
        }
        // (That of a private window counts for it alone.)
        c.env_remove("OXIDE_LOG");
        if let Some(v) = std::env::var_os("OXIDE_LOG").filter(|v| v != "off") {
            c.env("OXIDE_LOG", v);
        }
        if let Some(file) = Capture::of_window(&name) {
            c.env("OXIDE_CAPTURE", file);
        }
        c.spawn().map(drop)
    };
    run().inspect_err(|e| tracing::warn!(error = %e, "couldn't open another window")).is_ok()
}

struct WindowState {
    gfx: Gfx,
    window: Arc<Window>,
    shell: Shell,
    scene: Scene,
    ui_state: UiState,
    input: Input,
    modifiers: ModifiersState,
    outcome: UiOutcome,
    edge: Option<ResizeDirection>,
    cursor: CursorIcon,
    shown: bool,
    /// When this version, which is new here, has shown that it works.
    proof_at: Option<Instant>,
    clicks_near: crate::ui::DoubleClick,
    next_blink: Option<Instant>,
    /// When to look for moving pictures nobody sees any more.
    tidy_at: Option<Instant>,
    /// Where this window is when it isn't maximized ([`Place`]); whether it has moved since it
    /// was looked at, and whether the profile has yet to hear of it.
    place: Option<Place>,
    place_moved: bool,
    maximize_later: bool,
    focused_once: bool,
    place_unsaved: bool,
    place_stored: Instant,
    /// Threads that still delete what the user cleared.
    clearing: Vec<std::thread::JoinHandle<()>>,
    /// The pages that were open, and whether some of them have closed: their pictures go
    /// once a frame was painted without them.
    open: std::collections::HashSet<oxide_core::TabId>,
    closed: bool,
    loader: Loader,
    /// Last element reported under the pointer, per tab (for `:hover` and mouseover).
    page_hover: Option<(TabId, Option<oxide_html::NodeId>)>,
    /// The page that receives keystrokes: the last one clicked, until the chrome is used.
    page_focus: Option<TabId>,
    /// The page the user last asked to copy or cut in, and when: a page's clipboard
    /// write is only honoured right after one.
    copy_request: Option<(TabId, Instant)>,
    /// Keys that a page heard being pressed.
    page_keys: std::collections::HashMap<PhysicalKey, (TabId, u64)>,
    /// Files dropped on the window just now.
    dropped: Vec<std::path::PathBuf>,
    /// When and where the user last pressed the secondary button in a page: it may have a
    /// menu right after.
    page_menu_at: Option<(TabId, Instant, Point)>,
    /// What the user did in pages lately, and what it is good for.
    clicks: crate::clicks::Clicks,
    /// The notifications of pages.
    notices: crate::notices::Notices,
    passwords: crate::passwords::hub::Hub,
    copied: passwords::Copied,
    /// What was last known of a new version.
    version: Option<oxide_core::updates::State>,
    /// The change of the downloads list that was saved last.
    downloads_saved: u64,
    /// The tab whose element is shown fullscreen (the window is in zen mode for it).
    page_fullscreen: Option<TabId>,
    /// The pointer position last sent to a page.
    page_pointer: Option<(TabId, f32, f32)>,
    /// Whether the input method is on (a page's text field has focus), and where its
    /// window was last placed (the caret, in logical px).
    /// (`None`: it is a field of the window itself.)
    ime: Option<(Option<TabId>, oxide_gfx::Rect)>,
    /// Where history, bookmarks and the session are saved (`None`: memory only).
    profile: Option<Profile>,
    /// The same for a private window, which only takes the settings and the bookmarks from it,
    /// and gives it none but the bookmarks the user makes.
    base: Option<Profile>,
    prefs: prefs::Prefs,
    last_save: Instant,
    /// Something couldn't be saved: when to try again.
    save_again: Option<Instant>,
    /// The user has just started it, so it is what they want to see. (Windows leaves it behind
    /// others if the setup program did that for them, or if starting took a moment.)
    comes_forward: bool,
    /// It closes with all others, to come back with them.
    quitting: bool,
    capture: Option<Capture>,
    capture_frame_at: Option<Instant>,
    capture_steps: std::collections::VecDeque<CaptureStep>,
    capture_wait: Option<Instant>,
    capture_say: bool,
    /// The next frame is kept, with this page (`looks_wrong.rs`).
    looks_wrong: Option<TabId>,
    /// The viewport size last sent to each tab's broker, and the latest one shown.
    viewports: std::collections::HashMap<oxide_core::TabId, (u64, oxide_css::media::MediaContext)>,
    /// (In px of the window.)
    last_viewport: Option<(f32, f32)>,
    /// The layout and scroll position last sent to each tab's page.
    geometry_sent: std::collections::HashMap<oxide_core::TabId, (u64, u64, usize, Instant)>,
    /// When a layout that was held back is to be sent.
    geometry_due: Option<Instant>,
    scroll_sent: std::collections::HashMap<oxide_core::TabId, (u64, i64, i64)>,
}

/// So long a new version has to run to count as one that works.
const PROOF: Duration = Duration::from_secs(30);

/// A new version that can't do that is no good here: it ends, and the one before comes back
/// (`oxide_setup::trial`). Any other goes on without saving.
fn can_read_the_profile(readable: bool) -> Result<()> {
    let bad = start::on_trial() && (!readable || oxide_net::schema::failed_on_trial());
    anyhow::ensure!(!bad, "this version can't use the profile that is there");
    Ok(())
}

fn theme_from(t: Option<winit::window::Theme>) -> ThemeMode {
    match t {
        Some(winit::window::Theme::Light) => ThemeMode::Light,
        _ => ThemeMode::Dark,
    }
}

impl App {
    fn create_window(&mut self, event_loop: &ActiveEventLoop) -> Result<()> {
        // The profile restores the last session, history and bookmarks; without one
        // (no writable folder) everything lives in memory for this run.
        let mut readable = true;
        let mut profile = Profile::default_dir().and_then(|dir| match Profile::open(&dir) {
            Ok(p) => {
                tracing::info!(dir = %dir.display(), "profile opened");
                Some(p)
            }
            Err(e) => {
                tracing::warn!(dir = %dir.display(), error = %e, "profile unavailable; nothing will be saved");
                readable = e.was_so_before();
                None
            }
        });
        can_read_the_profile(readable)?;
        let private = self.opening.private;
        let base = if private { profile.take() } else { None };
        // Before anything is read: the last window that closes may still be clearing it.
        let open = profile.as_ref().and_then(|p| prefs::held(p.dir()));
        let settings = profile
            .as_ref()
            .or(base.as_ref())
            .and_then(prefs::of_profile)
            .map(|rows| if private { prefs::in_private(rows) } else { rows })
            .map(|(values, sites)| Settings::of(values, sites))
            .unwrap_or_default();
        let how = match self.opening.again {
            Some(id) => Start::Again(id),
            None => Start::User { restore: settings.get("start.open") == "session" },
        };
        let begun = match profile.as_mut().map(|p| p.begin(how)) {
            Some(Ok(Some(b))) => Some(b),
            // Another window has those tabs by now.
            Some(Ok(None)) => {
                event_loop.exit();
                return Ok(());
            }
            Some(Err(e)) => {
                tracing::warn!(error = %e, "the profile can't be used; nothing will be saved");
                profile = None;
                None
            }
            None => None,
        };
        #[allow(unused_mut)]
        let mut attrs = Window::default_attributes()
            .with_title(if private { "Oxide (private)" } else { "Oxide" })
            .with_inner_size(LogicalSize::new(1360.0, 860.0))
            .with_min_inner_size(LogicalSize::new(640.0, 420.0))
            .with_decorations(false)
            .with_visible(false)
            .with_window_icon(crate::brand::window_icon());
        #[cfg(target_os = "windows")]
        {
            use winit::platform::windows::{CornerPreference, WindowAttributesExtWindows};
            attrs = attrs.with_undecorated_shadow(true).with_corner_preference(CornerPreference::Round);
        }
        #[cfg(target_os = "macos")]
        {
            use winit::platform::macos::WindowAttributesExtMacOS;
            // Keep the native traffic lights; content extends underneath the titlebar.
            attrs = attrs.with_decorations(true).with_titlebar_transparent(true).with_title_hidden(true).with_fullsize_content_view(true);
        }
        let capture = Capture::from_env();
        // (Of last time's windows, the user is in the one that opened the others.)
        let comes_forward = capture.is_none() && self.opening.again.is_none();
        if capture.is_some() {
            attrs = Capture::place(attrs);
        } else if self.opening.again.is_some() {
            // The user is in the window that opened this one.
            attrs = attrs.with_active(false);
        }
        // Where it was. (A captured window is placed by who captures it.)
        let place = begun.as_ref().and_then(|b| b.place).filter(|_| capture.is_none());
        if let Some(p) = place {
            attrs = attrs.with_position(PhysicalPosition::new(p.x, p.y)).with_inner_size(PhysicalSize::new(p.w as u32, p.h as u32));
        }
        let window = Arc::new(event_loop.create_window(attrs)?);
        if capture.is_none() {
            // (Another screen may have another scale: the size is asked for once more.)
            if let Some(p) = place {
                let _ = window.request_inner_size(PhysicalSize::new(p.w as u32, p.h as u32));
            }
            // Always last: nothing stored leaves a window where nobody sees it.
            fit::onto_screen(&window);
            // (Maximizing activates it: a window that another one brought back waits until the
            // user is in it.)
            if place.is_some_and(|p| p.maximized) && self.opening.again.is_none() {
                window.set_maximized(true);
            }
        }
        let gfx = pollster::block_on(Gfx::new(window.clone()))?;
        let (browser, new, more) = begun.map_or_else(
            || {
                let marks = base.as_ref().and_then(|p| p.bookmarks().ok()).unwrap_or_default();
                (Browser::from_session(Default::default(), Vec::new(), marks), private, Vec::new())
            },
            |b| (b.browser, b.new, b.more),
        );
        let mut shell = Shell::with_browser(theme_from(window.theme()), browser);
        shell.private = private;
        shell.settings = settings;
        shell.maximized = window.is_maximized();
        let maximize_later = self.opening.again.is_some() && place.is_some_and(|p| p.maximized);
        shell.devtools.open = self.opening.devtools;
        if self.opening.again.is_none() {
            shell.start(!self.opening.typed.is_empty() || self.opening.link.is_some(), new);
        }
        for u in self.opening.typed.drain(..) {
            let url = shell.typed(&u);
            shell.open_typed(&url);
        }
        if let Some(url) = self.opening.link.take() {
            shell.open_link(&url);
        }
        let prefs = prefs::Prefs::new(self.proxy.clone(), profile.as_ref(), base.as_ref(), open);
        let proxy = std::sync::Mutex::new(self.proxy.clone());
        let wake: oxide_core::loader::Waker = Arc::new(move || {
            if let Ok(p) = proxy.lock() {
                let _ = p.send_event(Wake);
            }
        });
        let mut loader = match private {
            true => Loader::private(shell.browser.https_mode, wake)?,
            false => Loader::with_profile(shell.browser.https_mode, wake, profile.as_ref().map(|p| p.dir()))?,
        };
        if let Some(p) = &profile {
            loader.downloads().restore(p.downloads().unwrap_or_default());
            shell.downloads.items = loader.downloads().items();
        }
        if let Some(p) = profile.as_ref().or(base.as_ref()) {
            let filters = loader.start_filters(p.dir().join("Filters"), |f| prefs::set_filters(f, &shell.settings));
            shell.shield.filters = Some(filters);
        }
        if let Some(p) = &profile {
            let proxy = std::sync::Mutex::new(self.proxy.clone());
            let wake = move || {
                if let Ok(p) = proxy.lock() {
                    let _ = p.send_event(Wake);
                }
            };
            shell.history_page.finder = oxide_core::past::Finder::new(p.dir(), Arc::new(wake));
        }
        if !private {
            // What was chosen while installing.
            if profile.is_some()
                && let Some(how) = start::chosen_updates()
            {
                shell.settings.set("updates.how", &how);
            }
            shell.update.updates = Some(loader.start_updates(prefs::wishes(&shell.settings)));
            shell.update.note = start::taken_back().map(crate::updates::Note::TakenBack);
        }
        loader.set_renderer(oxide_core::script::RendererMode::default_for_app());
        // Page layout runs on its own thread; it wakes the event loop when one is ready.
        let layout_proxy = std::sync::Mutex::new(self.proxy.clone());
        shell.layout_worker = Some(crate::webview::LayoutWorker::spawn(Arc::new(move || {
            if let Ok(p) = layout_proxy.lock() {
                let _ = p.send_event(Wake);
            }
        })));
        let find_proxy = std::sync::Mutex::new(self.proxy.clone());
        shell.find.searcher = Some(crate::find::Searcher::spawn(Arc::new(move || {
            if let Ok(p) = find_proxy.lock() {
                let _ = p.send_event(Wake);
            }
        })));
        let proxy = self.proxy.clone();
        let notices = crate::notices::screen(
            capture.is_none(),
            Arc::new(move || {
                let _ = proxy.send_event(Wake);
            }),
        );
        // (Cookies, storage and the cache are open by now.)
        can_read_the_profile(true)?;
        window.request_redraw();
        let dir = profile.as_ref().or(base.as_ref()).map(|p| p.dir().to_path_buf());
        self.win = Some(WindowState {
            passwords: passwords::hub(dir, capture.is_some(), self.proxy.clone()),
            copied: passwords::Copied::default(),
            gfx,
            window,
            shell,
            scene: Scene::default(),
            ui_state: UiState::default(),
            input: Input::default(),
            modifiers: ModifiersState::empty(),
            outcome: UiOutcome {
                redraw: false,
                animates: false,
                wake: None,
                animating: false,
                cursor: CursorKind::Default,
                in_drag_region: false,
            },
            edge: None,
            cursor: CursorIcon::Default,
            shown: false,
            proof_at: None,
            clicks_near: Default::default(),
            page_hover: None,
            page_focus: None,
            copy_request: None,
            page_keys: Default::default(),
            dropped: Vec::new(),
            version: None,
            page_menu_at: None,
            clicks: Default::default(),
            notices: crate::notices::Notices::new(notices),
            downloads_saved: 0,
            page_fullscreen: None,
            page_pointer: None,
            ime: None,
            profile,
            base,
            prefs,
            capture,
            capture_frame_at: None,
            capture_steps: Default::default(),
            capture_wait: None,
            capture_say: false,
            looks_wrong: None,
            viewports: Default::default(),
            last_viewport: None,
            geometry_sent: Default::default(),
            geometry_due: None,
            scroll_sent: Default::default(),
            last_save: Instant::now(),
            save_again: None,
            comes_forward,
            quitting: false,
            next_blink: None,
            tidy_at: None,
            place,
            place_moved: true,
            maximize_later,
            focused_once: false,
            place_unsaved: false,
            place_stored: Instant::now(),
            clearing: Vec::new(),
            open: Default::default(),
            closed: false,
            loader,
        });
        if let Some(w) = self.win.as_mut() {
            w.go_on_clearing();
        }
        // The other windows of last time.
        more.into_iter().for_each(|id| {
            let _ = open_window(Another::Again(id));
        });
        Ok(())
    }
}

impl ApplicationHandler<Wake> for App {
    fn user_event(&mut self, event_loop: &ActiveEventLoop, _event: Wake) {
        let Some(w) = self.win.as_mut() else { return };
        let mut changed = false;
        // Layouts finished off-thread: paint them.
        if let Some(worker) = w.shell.layout_worker.as_mut()
            && worker.collect(&mut w.shell.layouts)
        {
            for (tab, nav) in worker.take_failed() {
                w.loader.crash(tab, nav, "its layout failed");
            }
            w.window.request_redraw();
        }
        if w.shell.find.hear() {
            w.window.request_redraw();
        }
        if w.loader.downloads().take_news() {
            w.show_downloads();
            for id in w.loader.downloads().take_asks() {
                w.ask_place(id, true);
            }
            changed = true;
        }
        changed |= w.settings_news();
        changed |= w.shell.history_page.hear();
        w.notices_news();
        changed |= w.password_news();
        // (A minimized window paints no frame that would.)
        w.apply_settings();
        // The user keeps the window for its downloads.
        w.quitting &= w.shell.downloads.quitting;
        changed |= w.hear(event_loop);
        changed |= w.shell.browser.hear(&w.shell.frames);
        // News of its lists comes this way, and what pages log.
        changed |= w.shell.shield.open || w.shell.devtools.open;
        // So does that of a new version.
        if w.proof_at.take_if(|at| Instant::now() >= *at).is_some() && !oxide_net::schema::failed_on_trial() {
            oxide_net::schema::keep_copies(false);
            if start::is_first() && w.shell.settings.bool("updates.news") {
                w.shell.update.note = Some(crate::updates::Note::Updated(oxide_core::updates::this_version()));
                changed = true;
            }
            std::thread::spawn(start::proved);
        }
        let version = w.shell.update.updates.as_ref().map(oxide_core::updates::Updates::state);
        changed |= version != w.version;
        w.version = version;
        for ev in w.loader.drain() {
            use oxide_core::loader::LoadEvent;
            if let LoadEvent::Navigate { tab, nav, post, .. } = &ev {
                w.password_page_leaves(*tab, *nav, post.is_some());
            }
            let is_frame_event = matches!(&ev, LoadEvent::Done { tab, .. } | LoadEvent::Updated { tab, .. } | LoadEvent::ImagesUpdated { tab, .. } if oxide_core::frames::is_frame(*tab));
            let Some(ev) = w.clicks.arrive(ev, &mut w.shell, &mut w.loader) else {
                changed |= is_frame_event;
                continue;
            };
            // New tabs only as the user acts: no page opens them by itself.
            let Some(ev) = w.clicks.windows(ev, &mut w.shell, &mut w.loader, &mut changed) else { continue };
            // A menu, right after the user asked for one there.
            if let LoadEvent::Menu { tab, nav, link, image } = ev {
                let frames = &w.shell.frames;
                let asked = |(t, at, _): &mut (TabId, Instant, Point)| at.elapsed() < Duration::from_secs(2) && frames.within(tab, *t);
                if let Some((.., at)) = w.page_menu_at.take_if(asked)
                    && w.shell.page_of(tab).is_some_and(|(n, _)| n == nav)
                {
                    w.shell.page_menu = Some(crate::page_menu::PageMenu::new(tab, nav, link, image, at));
                    changed = true;
                }
                continue;
            }
            // Something that takes a click, or the user's yes.
            if let LoadEvent::Site { tab, nav, ask } = ev {
                let done = crate::questions::ask(&mut w.shell, &mut w.clicks, (tab, nav), ask);
                changed |= done == crate::questions::Done::Asked;
                w.site_done(done);
                continue;
            }
            // The picker of a control: right after the user did something in that very page.
            if let LoadEvent::OpenPicker { tab, nav, node } = ev {
                if w.clicks.in_page(&w.shell, tab) && w.open_picker(tab, nav, node) {
                    // It doesn't come back by itself when the user closes it.
                    w.clicks.spend(&w.shell, tab);
                    changed = true;
                }
                continue;
            }
            // Something is missing in a form that the user wanted to send.
            if let LoadEvent::Complain { tab, nav, node, text } = ev {
                if w.shell.on_screen(tab, nav) {
                    w.shell.complaint = Some(crate::complaint::Complaint { tab, nav, node, text, until: None });
                    changed = true;
                }
                continue;
            }
            // An element asks for fullscreen: granted to the active tab right after the user
            // interacted with it; otherwise (and for frames) the page hears it was refused.
            if let LoadEvent::Fullscreen { tab, nav, on } = ev {
                let current = w.shell.browser.active_tab().is_some_and(|t| t.id == tab && t.nav == nav);
                // One each time: a page the user made leave fullscreen doesn't go back by itself.
                let allowed = on
                    && current
                    && match w.page_fullscreen == Some(tab) {
                        // For another of its elements, unless the user has just left.
                        true => w.shell.zen,
                        false => w.clicks.spend(&w.shell, tab),
                    };
                if allowed {
                    w.page_fullscreen = Some(tab);
                    if !w.shell.zen {
                        w.apply(Action::Run(Command::ToggleZen), event_loop);
                    }
                } else if on {
                    w.loader.send(tab, oxide_core::script::HostMsg::FullscreenExited);
                } else if w.page_fullscreen == Some(tab) {
                    w.page_fullscreen = None;
                    if w.shell.zen {
                        w.apply(Action::Run(Command::ToggleZen), event_loop);
                    }
                }
                changed = true;
                continue;
            }
            // A copy or cut in the page: onto the clipboard if the user just asked for one.
            if let LoadEvent::Copy { tab, nav, text } = ev {
                if w.shell.page_of(tab).is_some_and(|(n, _)| n == nav)
                    && w.copy_request.is_some_and(|(t, at)| t == tab && at.elapsed() < Duration::from_secs(2))
                {
                    w.copy_request = None;
                    set_clipboard(&text);
                }
                continue;
            }
            // A page asked to scroll (`scrollTo`, `scrollIntoView`): the window owns scrolling.
            if let LoadEvent::ScrollTo { tab, nav, x, y, smooth } = ev {
                let current = match w.shell.frames.get(tab) {
                    Some(f) => f.nav == nav,
                    None => w.shell.browser.tab(tab).is_some_and(|t| t.nav == nav),
                };
                if current {
                    w.shell.page_scroll.insert(tab, y);
                    w.shell.page_scroll_x.insert(tab, x);
                    w.shell.coming_back.remove(&tab);
                    if smooth {
                        w.shell.scroll_glides.insert(tab);
                    } else {
                        w.shell.scroll_jumps.insert(tab);
                        w.shell.scroll_glides.remove(&tab);
                    }
                    changed = true;
                }
                continue;
            }
            if let LoadEvent::Pointer { tab, nav, ask } = ev {
                if w.shell.page_of(tab).is_some_and(|(n, _)| n == nav) {
                    use oxide_core::script::PointerAsk;
                    use oxide_layout::texts::Point;
                    let selection = w.shell.selections.entry(tab).or_default().of_page(nav);
                    match ask {
                        PointerAsk::PressTaken => selection.press_taken(),
                        PointerAsk::Select(ends) => {
                            let point = |(node, at)| Point { node, at };
                            selection.set(ends.map(|(a, b)| (point(a), point(b))));
                        }
                        ask => {
                            changed |= w.shell.scrolling.ask(tab, nav, ask);
                            continue;
                        }
                    }
                    changed = true;
                }
                continue;
            }
            changed |= w.clicks.apply(ev, &mut w.shell, &mut w.loader);
        }
        changed |= w.blocked_now() != w.shell.shield.blocked;
        changed |= w.look_for_passwords();
        if changed {
            w.shell.palette.invalidate();
            w.window.request_redraw();
        }
    }

    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.win.is_none() {
            match self.create_window(event_loop) {
                // Hidden windows get no RedrawRequested on Windows: paint the first frame
                // directly, which also reveals the window without a white flash.
                Ok(()) => {
                    if let Some(w) = self.win.as_mut() {
                        w.frame(event_loop);
                    }
                }
                Err(e) => {
                    self.error = Some(e);
                    event_loop.exit();
                }
            }
        }
    }

    fn new_events(&mut self, _event_loop: &ActiveEventLoop, cause: StartCause) {
        if let (StartCause::ResumeTimeReached { .. }, Some(w)) = (cause, &mut self.win)
            && w.next_blink.is_some_and(|t| Instant::now() >= t)
        {
            // (Once: a window that is put away may not get to paint.)
            w.next_blink = None;
            w.window.request_redraw();
        }
        if let Some(w) = &mut self.win {
            w.copied.tidy();
        }
        if let Some(w) = &mut self.win
            && w.tidy_at.is_some_and(|t| Instant::now() >= t)
        {
            w.tidy_at = w.tidy();
        }
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, _id: WindowId, event: WindowEvent) {
        let Some(w) = self.win.as_mut() else { return };
        match event {
            WindowEvent::CloseRequested => w.close(event_loop, false),
            WindowEvent::RedrawRequested => w.frame(event_loop),
            WindowEvent::Moved(_) => w.place_moved = true,
            WindowEvent::Resized(size) => {
                w.place_moved = true;
                let scale = w.window.scale_factor() as f32;
                w.gfx.resize(size.width, size.height, scale);
                w.shell.maximized = w.window.is_maximized();
                w.window.request_redraw();
            }
            WindowEvent::ScaleFactorChanged { scale_factor, .. } => {
                let size = w.window.inner_size();
                w.gfx.resize(size.width, size.height, scale_factor as f32);
                w.window.request_redraw();
            }
            WindowEvent::ThemeChanged(t) => {
                w.shell.system_theme = theme_from(Some(t));
                w.window.request_redraw();
            }
            WindowEvent::ModifiersChanged(m) => {
                w.modifiers = m.state();
                w.input.modifier_new_tab = w.modifiers.control_key() || w.modifiers.super_key();
                w.input.shift = w.modifiers.shift_key();
                w.input.ctrl = w.input.modifier_new_tab;
            }
            WindowEvent::CursorMoved { position, .. } => w.on_cursor(position),
            // The real pointer is never in a captured window; only posted moves are.
            // One for each file; `about_to_wait` has them all.
            WindowEvent::DroppedFile(path) => w.dropped.push(path),
            WindowEvent::CursorLeft { .. } if w.capture.is_some() => {}
            // (A tab that is dragged may be let go outside: it still counts where.)
            WindowEvent::CursorLeft { .. } if w.shell.arrange.drag.is_some_and(|d| d.moving) => {}
            WindowEvent::CursorLeft { .. } => {
                w.input.mouse = None;
                w.window.request_redraw();
            }
            WindowEvent::MouseInput { state, button, .. } => w.on_mouse(state, button, event_loop),
            WindowEvent::MouseWheel { delta, .. } => {
                let (dx, dy) = match delta {
                    MouseScrollDelta::LineDelta(x, y) => (-x * 48.0, -y * 48.0),
                    MouseScrollDelta::PixelDelta(p) => (-(p.x as f32) / w.gfx.scale(), -(p.y as f32) / w.gfx.scale()),
                };
                // Ctrl makes the page larger or smaller.
                if w.modifiers.control_key() && dy != 0.0 {
                    let cmd = if dy < 0.0 { Command::ZoomIn } else { Command::ZoomOut };
                    return w.apply_and_draw(Action::Run(cmd), event_loop);
                }
                // Shift turns the wheel sideways.
                let (dx, dy) = if w.modifiers.shift_key() && dx == 0.0 { (dy, 0.0) } else { (dx, dy) };
                w.input.scroll_x += dx;
                w.input.scroll += dy;
                w.window.request_redraw();
            }
            WindowEvent::KeyboardInput { event, is_synthetic: false, .. } => {
                if event.state == ElementState::Pressed {
                    w.on_key(&event, event_loop);
                } else {
                    w.page_key(&event, false);
                }
            }
            WindowEvent::Ime(ime) => w.on_ime(ime),
            WindowEvent::Focused(_) | WindowEvent::Occluded(false) => {
                if let (WindowEvent::Focused(true), Some(p)) = (&event, &w.profile) {
                    p.used();
                }
                if event == WindowEvent::Focused(false) {
                    // What the pointer does in another program isn't heard here.
                    w.shell.arrange.drag = None;
                    w.shell.bookmarks_page.let_go();
                    w.page_keys.clear();
                }
                if event == WindowEvent::Focused(true) {
                    w.focused_once = true;
                }
                if event == WindowEvent::Focused(true) {
                    // They may come from Windows' settings.
                    w.shell.settings_page.looked = false;
                }
                // (The user may come from the system's settings.)
                w.shell.reduced_motion = look::reduced_motion(&w.shell.settings);
                w.window.request_redraw();
            }
            _ => {}
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        if let Some(w) = self.win.as_mut()
            && !w.dropped.is_empty()
        {
            let files = std::mem::take(&mut w.dropped);
            if let Some(at) = w.pointer_now() {
                w.drop_files(at, files);
            }
        }
        if let Some(w) = self.win.as_mut() {
            // (Not as the window gets the focus: a click that brought it there would land on
            // something else.)
            if w.maximize_later && w.focused_once && !w.input.down {
                w.maximize_later = false;
                w.window.set_maximized(true);
            }
            w.note_place();
            // (Nothing else may wake a window that was only moved.)
            if w.place_unsaved && w.place_stored.elapsed() >= Duration::from_secs(1) {
                w.place_stored = Instant::now();
                w.store_place();
            }
        }
        let next_of = |w: &WindowState| {
            let place = w.place_unsaved.then(|| w.place_stored + Duration::from_secs(1));
            w.next_blink.into_iter().chain(w.tidy_at).chain(w.copied.due()).chain(place).min()
        };
        let mut next = self.win.as_ref().and_then(next_of);
        // Windows may not ask a window outside the desktop to paint, so a captured one also
        // paints when its picture is wanted, and every second.
        if let Some(w) = self.win.as_mut()
            && w.capture.is_some()
        {
            let now = Instant::now();
            let turn = w.follow_orders(event_loop);
            if turn == CaptureTurn::Closed {
                return;
            }
            let Some(c) = &w.capture else { return };
            if turn == CaptureTurn::Frame || c.is_ready() || w.capture_frame_at.is_none_or(|t| now >= t) {
                w.capture_frame_at = Some(now + Duration::from_secs(1));
                w.frame(event_loop);
                next = next_of(w);
            }
            let Some(c) = &w.capture else { return };
            let look = match w.capture_wait {
                Some(until) => until.min(w.capture_frame_at.unwrap_or(now + Duration::from_secs(1))),
                None if c.is_reading() => now + Duration::from_millis(16),
                None => now + Duration::from_millis(30),
            };
            next = Some(next.map_or(look, |t| t.min(look)));
        }
        let flow = match next {
            Some(t) => ControlFlow::WaitUntil(t),
            None => ControlFlow::Wait,
        };
        event_loop.set_control_flow(flow);
    }
}

/// Whether a key types something.
fn types(text: Option<&str>) -> bool {
    text.is_some_and(|t| !t.is_empty() && !t.chars().any(char::is_control))
}

/// Whether a key does something in a page. Escape is for leaving things, keys like Shift do
/// nothing alone, and those for the sound or the screen aren't meant for it.
fn acts(logical_key: &Key, text: Option<&str>) -> bool {
    use NamedKey::*;
    match logical_key {
        Key::Character(_) => true,
        Key::Named(k) => matches!(
            k,
            Enter | Space | Tab | Backspace | Delete | ArrowUp | ArrowDown | ArrowLeft | ArrowRight | Home | End | PageUp | PageDown
        ),
        _ => types(text),
    }
}

#[derive(PartialEq, Eq)]
enum CaptureTurn {
    Idle,
    Frame,
    Closed,
}

enum CaptureStep {
    Order(crate::capture::Order),
    Press,
    Release,
    Drag { coords: Coords, from: (f32, f32), to: (f32, f32), step: u32, steps: u32 },
}

/// The least time between two layouts of one document that its page hears of.
const GEOMETRY_PACE: Duration = Duration::from_millis(100);

impl WindowState {
    fn active_pane(&self) -> Option<Rect> {
        let tab = self.shell.browser.active_tab().map(|t| t.id)?;
        self.shell.panes.iter().find(|p| p.0 == tab).map(|p| p.1)
    }

    fn capture_move(&mut self, coords: Coords, x: f32, y: f32) {
        let (wx, wy) = match coords {
            Coords::Window => (x, y),
            Coords::Page => {
                let Some(r) = self.active_pane() else { return };
                (r.x + x, r.y + y)
            }
        };
        let s = self.gfx.scale() as f64;
        self.on_cursor(PhysicalPosition::new(wx as f64 * s, wy as f64 * s));
    }

    fn capture_say_state(&self) {
        if let (Some(t), Some(c)) = (self.shell.browser.active_tab(), &self.capture) {
            let of = |m: &std::collections::HashMap<_, f32>| m.get(&t.id).copied().unwrap_or(0.0);
            let stuck = self.shell.browser.is_unresponsive(t.id);
            let (height, y) = (of(&self.shell.page_height), of(&self.shell.page_scroll));
            let loading = t.load_progress().is_some();
            c.say(&format!("height {height}\nscroll {y}\nloading {loading}\nstuck {stuck}\nurl {}\ntitle {}\n", t.url(), t.title));
        }
    }

    /// Does what a wish for a picture asks for (`capture.rs`).
    fn follow_orders(&mut self, event_loop: &ActiveEventLoop) -> CaptureTurn {
        use crate::capture::Order;
        if let Some(orders) = self.capture.as_mut().and_then(Capture::orders) {
            self.capture_say = !orders.is_empty();
            self.capture_steps.extend(orders.into_iter().map(CaptureStep::Order));
            self.capture_wait = None;
        }
        let Some(c) = &self.capture else { return CaptureTurn::Idle };
        if !c.is_reading() || c.is_ready() {
            return CaptureTurn::Idle;
        }
        if let Some(until) = self.capture_wait {
            if Instant::now() < until {
                return CaptureTurn::Idle;
            }
            self.capture_wait = None;
        }
        let mut ran = false;
        let mut yielded = false;
        while let Some(step) = self.capture_steps.pop_front() {
            ran = true;
            match step {
                CaptureStep::Order(Order::Set(key, value)) => {
                    self.shell.settings.set(&key, &value);
                }
                CaptureStep::Order(Order::Size(w, h)) => {
                    let (now_w, now_h) = self.gfx.logical_size();
                    if let Some(r) = self.active_pane() {
                        let size = winit::dpi::LogicalSize::new((now_w + w - r.w).max(300.0), (now_h + h - r.h).max(200.0));
                        let _ = self.window.request_inner_size(size);
                    }
                }
                CaptureStep::Order(Order::Open(address)) => {
                    let url = self.shell.typed(&address);
                    self.shell.open_typed(&url);
                }
                CaptureStep::Order(Order::Scroll(y)) => {
                    if let Some(t) = self.shell.browser.active_tab().map(|t| t.id) {
                        self.shell.page_scroll.insert(t, y);
                        self.shell.scroll_jumps.insert(t);
                    }
                }
                CaptureStep::Order(Order::Page) => {
                    let scale = self.gfx.scale();
                    let whole = self.gfx.logical_size();
                    if let Some(r) = self.active_pane()
                        && let Some(c) = &mut self.capture
                    {
                        let r = r.intersect(&Rect::new(0.0, 0.0, whole.0, whole.1));
                        c.only([r.x, r.y, r.w, r.h].map(|n| (n * scale).round().max(0.0) as u32));
                    }
                }
                CaptureStep::Order(Order::Quit) => {
                    if let Some(c) = &self.capture {
                        c.say("quit");
                    }
                    self.capture_steps.clear();
                    self.capture_wait = None;
                    self.close(event_loop, true);
                    return CaptureTurn::Closed;
                }
                CaptureStep::Order(Order::Wait(ms)) => {
                    self.capture_wait = Some(Instant::now() + Duration::from_millis(ms));
                    yielded = true;
                    break;
                }
                CaptureStep::Order(Order::Move(coords, x, y)) => {
                    self.capture_move(coords, x, y);
                    yielded = true;
                    break;
                }
                CaptureStep::Order(Order::Click(coords, x, y)) => {
                    self.capture_steps.push_front(CaptureStep::Release);
                    self.capture_steps.push_front(CaptureStep::Press);
                    self.capture_move(coords, x, y);
                    yielded = true;
                    break;
                }
                CaptureStep::Order(Order::Down(coords, x, y)) => {
                    self.capture_steps.push_front(CaptureStep::Press);
                    self.capture_move(coords, x, y);
                    yielded = true;
                    break;
                }
                CaptureStep::Order(Order::Up(coords, x, y)) => {
                    self.capture_steps.push_front(CaptureStep::Release);
                    self.capture_move(coords, x, y);
                    yielded = true;
                    break;
                }
                CaptureStep::Order(Order::Drag(coords, x1, y1, x2, y2)) => {
                    let dist = (x2 - x1).hypot(y2 - y1).ceil() as u32;
                    let steps = (dist / 16).clamp(4, 20);
                    self.capture_steps.push_front(CaptureStep::Release);
                    self.capture_steps.push_front(CaptureStep::Drag { coords, from: (x1, y1), to: (x2, y2), step: 1, steps });
                    self.capture_steps.push_front(CaptureStep::Press);
                    self.capture_move(coords, x1, y1);
                    yielded = true;
                    break;
                }
                CaptureStep::Order(Order::Type(text)) => {
                    for ch in text.chars() {
                        let s = ch.to_string();
                        let key = if ch == ' ' { Key::Named(NamedKey::Space) } else { Key::Character(s.as_str().into()) };
                        self.press(&key, Some(s.as_str()), ModifiersState::empty(), event_loop);
                    }
                    yielded = true;
                    break;
                }
                CaptureStep::Order(Order::Key(chord)) => {
                    let (key, text, mods) = chord.to_key();
                    self.press(&key, text.as_deref(), mods, event_loop);
                    yielded = true;
                    break;
                }
                CaptureStep::Press => {
                    self.on_mouse(ElementState::Pressed, MouseButton::Left, event_loop);
                    yielded = true;
                    break;
                }
                CaptureStep::Release => {
                    self.on_mouse(ElementState::Released, MouseButton::Left, event_loop);
                    yielded = true;
                    break;
                }
                CaptureStep::Drag { coords, from, to, step, steps } => {
                    let t = step as f32 / steps as f32;
                    self.capture_move(coords, from.0 + (to.0 - from.0) * t, from.1 + (to.1 - from.1) * t);
                    if step < steps {
                        self.capture_steps.push_front(CaptureStep::Drag { coords, from, to, step: step + 1, steps });
                    }
                    yielded = true;
                    break;
                }
            }
        }
        if !yielded && self.capture_steps.is_empty() && self.capture_wait.is_none() {
            if std::mem::take(&mut self.capture_say) {
                self.capture_say_state();
            }
            if let Some(c) = &mut self.capture {
                c.ready();
            }
            return CaptureTurn::Frame;
        }
        if ran { CaptureTurn::Frame } else { CaptureTurn::Idle }
    }

    fn frame(&mut self, event_loop: &ActiveEventLoop) {
        // The user left zen mode (Esc, F11): the page's fullscreen element is done.
        if !self.shell.zen
            && let Some(tab) = self.page_fullscreen.take()
        {
            self.loader.send(tab, oxide_core::script::HostMsg::FullscreenExited);
            // What the user did before that was for what they left.
            self.clicks.forget();
        }
        self.apply_settings();
        let now = Instant::now();
        self.shell.browser.hear(&self.shell.frames);
        self.look_for_passwords();
        let busy = self.shell.browser.tick(now);
        let theme = self.shell.theme();
        let (w, h) = self.gfx.logical_size();

        let build_start = Instant::now();
        let pressed_this_frame = self.input.pressed;
        // DevTools reads the active tab's console and network log.
        self.shell.devtools.log = match (self.shell.devtools.open, self.shell.browser.active_tab()) {
            (true, Some(t)) => self.loader.devtools_log(t.id),
            _ => None,
        };
        self.note_blocked();
        self.shell.downloads.folder = self.loader.downloads().dir();
        let revision = self.shell.settings.revision();
        let mut actions = Vec::new();
        let scale = self.gfx.scale();
        let outcome = {
            let mut ui = Ui::new(&mut self.scene, &mut self.gfx.text, theme, &self.input, &mut self.ui_state, now);
            ui.scale = scale;
            ui.calm = self.shell.settings.bool("look.calm");
            chrome::build(&mut ui, &mut self.shell, w, h, &mut actions);
            ui.finish()
        };
        self.shell.passwords_page.end_frame();
        self.shell.perf.build_ms = build_start.elapsed().as_secs_f32() * 1000.0;
        self.shell.settings_page.end_frame(&mut self.shell.settings);
        if std::mem::take(&mut self.shell.settings_page.unproven) {
            self.password_action(crate::passwords::PasswordAction::Page(crate::passwords::hub::Do::NoProof(None)));
        }
        if let Some(text) = self.ui_state.copied.take() {
            set_clipboard(&text);
        }
        if let Some(text) = self.ui_state.copied_secret.take() {
            self.copied.put(oxide_pass::Secret::new(text));
        }

        if let Some(c) = &self.capture {
            c.before_frame(&mut self.gfx);
        }
        if self.looks_wrong.is_some() {
            self.gfx.capture_next_frame();
        }
        let stats = self.gfx.render(&self.scene, theme.p().bg_sidebar);
        // (What was drawn before still counts as seen.)
        if stats.presented && std::mem::take(&mut self.closed) {
            self.gfx.trim_images();
        }
        if let Some(tab) = self.looks_wrong.take_if(|_| stats.presented) {
            let picture = self.gfx.take_capture();
            self.keep_what_looks_wrong(tab, picture);
        }
        if let Some(c) = &mut self.capture {
            c.after_frame(&mut self.gfx);
        }
        if stats.presented {
            self.shell.perf.encode_ms = stats.encode_ms;
            if outcome.animating || outcome.animates {
                self.shell.perf.record_present(now);
            }
        }
        if !self.shown {
            // Some swapchains will not present to a hidden window; reveal and paint again.
            self.window.set_visible(true);
            self.shown = true;
            if start::on_trial() {
                start::shown();
                self.proof_at = Some(Instant::now() + PROOF);
                let proxy = self.prefs.proxy.clone();
                // (Through the window's loop: one that hangs proves nothing.)
                std::thread::spawn(move || {
                    std::thread::sleep(PROOF + Duration::from_millis(50));
                    let _ = proxy.send_event(Wake);
                });
            }
            if self.comes_forward {
                self.window.focus_window();
            }
            self.window.request_redraw();
        }
        self.input.end_frame();
        self.outcome = outcome;

        // Page pointer reports arrive every frame; they never count as "something
        // happened" for redraw purposes, as other reports don't (that would redraw forever).
        let (page_input, actions): (Vec<Action>, Vec<Action>) = actions.into_iter().partition(|a| matches!(a, Action::PageInput { .. }));
        let acted = page_input.iter().any(|a| !matches!(a, Action::PageInput { event: PageEvent::Hover(_) | PageEvent::Pointer(..), .. }));
        self.route_page_input(page_input, pressed_this_frame);
        let had_actions = acted || !actions.iter().all(Action::is_report);
        for a in actions {
            self.apply(a, event_loop);
        }
        for (tab, nav) in self.shell.failed.drain(..) {
            self.loader.crash(tab, nav, "it couldn't be painted");
        }
        if let Some(worker) = &mut self.shell.layout_worker {
            for (tab, nav) in worker.take_failed() {
                self.loader.crash(tab, nav, "its layout failed");
            }
        }
        self.route_scrolling();
        self.dispatch_loads();
        let save = self.persist(false);
        let store = self.store_settings(false);
        self.update_cursor();
        self.update_ime();

        // The caret's blink, what waits in pages and what is to be saved are the only timers; everything else is
        // event- or animation-driven.
        let caret = match self.shell.palette.open {
            true => Some(self.shell.palette.opened_at),
            false => self.ui_state.editing.map(|e| e.since),
        };
        // (A caret that doesn't blink has no next time.)
        let blink = caret.filter(|_| theme.tokens.motion.caret_blink.is_finite()).map(|from| {
            let half = theme.tokens.motion.caret_blink;
            let since = now.saturating_duration_since(from).as_secs_f32();
            let next = ((since / half).floor() + 1.0) * half;
            from + Duration::from_secs_f32(next)
        });
        // Nobody sees pages move in a window that is put away.
        let seen = self.window.is_minimized() != Some(true);
        let wake = outcome.wake.filter(|_| seen);
        self.next_blink = [blink, wake, self.geometry_due.take(), save, store].into_iter().flatten().min();
        if self.tidy_at.is_none() {
            self.tidy_at = self.tidy();
        }
        let settings = self.shell.settings.revision() != revision;
        if outcome.redraw || busy || had_actions || settings || seen && (outcome.animates || !stats.presented) {
            self.window.request_redraw();
        }
    }

    /// Lets go of the frames of moving pictures out of view. Returns when to look again.
    fn tidy(&self) -> Option<Instant> {
        let now = oxide_css::animate::clock();
        let b = &self.shell.browser;
        let tabs = b.essentials.iter().chain(b.workspaces.iter().flat_map(|w| w.tabs.iter()));
        let pages = tabs.filter_map(|t| match &t.load {
            oxide_core::LoadState::Loaded(p) => Some(p),
            _ => None,
        });
        let mut held = false;
        for page in pages.chain(self.shell.frames.all().filter_map(|f| f.page())) {
            held |= page.images.tidy(now);
        }
        held.then(|| Instant::now() + Duration::from_secs(5))
    }

    /// Hands navigations queued by the model to the loader.
    fn dispatch_loads(&mut self) {
        self.shell.browser.apply_mute(&self.shell.frames);
        // Closed and hibernated tabs lose their loads and script threads.
        let b = &self.shell.browser;
        let live: std::collections::HashSet<oxide_core::TabId> = b
            .essentials
            .iter()
            .chain(b.workspaces.iter().flat_map(|w| w.tabs.iter()))
            .filter(|t| matches!(t.load, oxide_core::LoadState::Loading { .. } | oxide_core::LoadState::Loaded(_)))
            .map(|t| t.id)
            .collect();
        // Frames of closed, hibernated or failed tabs go first; live frames stay loaded.
        self.shell.frames.retain_tabs(|t| live.contains(&t), &mut self.loader);
        let b = &self.shell.browser;
        // (One that shows a page of the browser's own is the user's again.)
        self.shell.frames.retain_windows(|t| b.tab_any(t).is_some_and(|t| !t.is_internal()), &mut self.loader);
        let frames = &self.shell.frames;
        self.loader.retain(|t| live.contains(&t) || frames.get(t).is_some());
        self.shell.scrolling.retain(|t| live.contains(&t) || frames.get(t).is_some());
        self.closed |= self.open.iter().any(|t| !live.contains(t));
        self.open.clone_from(&live);
        // Frames come and go as long as their page is open.
        let s = &mut self.shell;
        let gone = |t: &TabId| match oxide_core::frames::is_frame(*t) {
            true => s.frames.get(*t).is_none(),
            false => s.browser.tab_any(*t).is_none(),
        };
        // (These hold on to a page and its pictures.)
        s.layouts.retain(|t, _| live.contains(t) || s.frames.get(*t).is_some());
        s.page_scroll.retain(|t, _| !gone(t));
        s.page_scroll_x.retain(|t, _| !gone(t));
        s.page_width.retain(|t, _| !gone(t));
        s.no_bar_x.retain(|t| !gone(t));
        s.scroll_glides.retain(|t| !gone(t));
        s.scroll_jumps.retain(|t| !gone(t));
        s.find.retain(|t| !gone(&t));
        s.page_height.retain(|t, _| !gone(t));
        s.frame_rects.retain(|t, _| !gone(t));
        s.selections.retain(|t, _| !gone(t));
        s.views.retain(|t, _| !gone(t));
        s.drawn.retain(|t, _| !gone(t));
        s.turned.retain(|t, _| !gone(t));
        let browser = &s.browser;
        s.popups.retain(|t, nav| browser.tab_any(t).is_some_and(|t| t.nav == nav));
        let frames = &s.frames;
        let there = |t: TabId, nav: u64| match frames.get(t) {
            Some(f) => f.nav == nav,
            None => browser.tab_any(t).is_some_and(|t| t.nav == nav),
        };
        s.questions.retain(there);
        self.notices.retain(there);
        let tab = |t: TabId| frames.get(t).is_some() || browser.tab_any(t).is_some();
        s.passwords.retain(tab);

        self.shell.follow_history(&mut self.loader);
        let requests = self.shell.browser.take_load_requests();
        if requests.is_empty() {
            return;
        }
        let (w, h) = self.gfx.logical_size();
        // New loads start at the size pages were last shown at (a guess before the first frame).
        let (width, height) = self.last_viewport.unwrap_or_else(|| {
            let side = self.shell.sidebar_open() && !self.shell.zen && !crate::layout::tabs_on_top(&self.shell.settings);
            ((w - if side { self.shell.settings.number("layout.side-width") } else { 0.0 }).max(320.0), h)
        });
        for r in requests {
            let zoom = self.shell.zoom_of(r.tab);
            let media = self.media_for(r.tab, (width / zoom).round(), (height / zoom).round());
            self.shell.come_back_to(r.tab, r.scroll);
            if r.asked_by.is_none() {
                self.shell.frames.unlink(r.tab, &mut self.loader);
            }
            self.loader.start_with(r.tab, r.nav, r.url, r.post, r.asked_by, media);
            self.loader.with_state(r.tab, r.nav, r.state);
        }
    }

    /// Does what came of something a page asked for, or of the user's answer.
    fn site_done(&mut self, done: crate::questions::Done) {
        use crate::questions::{Done, message};
        use oxide_core::script::SiteSaid;
        match done {
            Done::Say(to, said) => {
                // The page's copy of the answers is new before it hears of this one.
                self.apply_settings();
                self.tell_page(to, message(said));
            }
            Done::Read(to, id) => {
                self.apply_settings();
                let text = clipboard_text().filter(|t| t.len() <= oxide_core::script::MAX_CLIP).unwrap_or_default();
                self.tell_page(to, message(SiteSaid::Clip(id, Some(text))));
            }
            Done::Write(to, id, text) => {
                set_clipboard(&text);
                self.tell_page(to, message(SiteSaid::Wrote(id, true)));
            }
            Done::Notify(to, id, notice, site) => {
                let told = self.notices.show((to, id), &site, &notice, Instant::now());
                self.tell_noticed(told);
            }
            Done::CloseNotice(to, id) => {
                let told = self.notices.close((to, id));
                self.tell_noticed(told);
            }
            Done::Open(url) => oxide_core::external::open(&url),
            Done::Asked | Done::Nothing => {}
        }
    }

    fn tell_noticed(&self, told: Vec<(crate::notices::Whose, oxide_core::script::NoticeEvent)>) {
        for ((to, id), event) in told {
            self.tell_page(to, crate::questions::message(oxide_core::script::SiteSaid::Notice(id, event)));
        }
    }

    /// What happened to the notification that is shown.
    fn notices_news(&mut self) {
        let told = self.notices.heard();
        // The user clicked on it: they want to see its page.
        if let Some((((tab, _), _), _)) = told.iter().find(|(_, e)| *e == oxide_core::script::NoticeEvent::Click) {
            self.shell.browser.activate(self.shell.frames.root_of(*tab));
            if self.window.is_minimized() == Some(true) {
                self.window.set_minimized(false);
            }
            self.window.focus_window();
            self.window.request_redraw();
        }
        self.tell_noticed(told);
    }

    /// Tells a page something, unless another is in its place by now.
    fn tell_page(&self, (tab, nav): (TabId, u64), msg: oxide_core::script::HostMsg) {
        if let Some(h) = self.loader.host(tab).filter(|h| h.nav() == nav) {
            h.send(msg);
        }
    }

    /// Closes the window. If files are still coming, it asks first (`sure`: it did).
    fn close(&mut self, event_loop: &ActiveEventLoop, sure: bool) {
        let panel = &mut self.shell.downloads;
        if !sure && !panel.quitting && self.loader.downloads().active() > 0 {
            (panel.open, panel.quitting) = (true, true);
            self.window.request_redraw();
            return;
        }
        self.loader.downloads().close_all();
        // What is still being typed counts, and what is to be forgotten goes.
        self.shell.settings_page.end_frame(&mut self.shell.settings);
        self.store_settings(true);
        // Before it is known whether this is the last window: that one clears what is there.
        self.persist(true);
        self.clear_on_exit();
        if self.prefs.forget_past {
            self.persist(true);
        }
        self.store_place();
        // What was cleared has to be gone before the browser is.
        for t in self.clearing.drain(..) {
            let _ = t.join();
        }
        if let Some(p) = self.profile.as_ref().filter(|_| !self.quitting) {
            p.closed();
        }
        // Whoever starts Oxide from here on gets these tabs back, even if this process still
        // needs a moment to end.
        self.profile = None;
        event_loop.exit();
    }

    /// Closes all windows of this profile, which then all come back next time.
    fn close_all(&mut self, event_loop: &ActiveEventLoop, sure: bool, wait: Duration) {
        self.quitting = true;
        if let Some(p) = self.profile.as_mut().or(self.base.as_mut()) {
            p.close_others(wait);
        }
        self.close(event_loop, sure);
    }

    /// What other windows and programs say. True if there was anything.
    fn hear(&mut self, event_loop: &ActiveEventLoop) -> bool {
        if self.prefs.ends.swap(false, std::sync::atomic::Ordering::SeqCst) {
            self.quitting = true;
            self.close(event_loop, false);
        }
        if !self.prefs.words.swap(false, std::sync::atomic::Ordering::SeqCst) {
            return false;
        }
        let words = match self.profile.as_mut().map(Profile::words) {
            Some(Ok(words)) => words,
            Some(Err(e)) => {
                tracing::warn!(error = %e, "couldn't hear what another window says");
                return false;
            }
            None => return false,
        };
        // (Tabs that were sent come first: after "close" there is nobody to keep them.)
        let mut words = words;
        words.sort_by_key(|w| !matches!(w, Word::Tabs(_)));
        for word in &words {
            match word {
                Word::Open(url) => {
                    self.shell.open_link(url);
                    if self.capture.is_none() {
                        if self.window.is_minimized() == Some(true) {
                            self.window.set_minimized(false);
                        }
                        self.window.focus_window();
                    }
                }
                Word::Close => {
                    self.quitting = true;
                    self.close(event_loop, false);
                }
                Word::Cleared(what, since) => {
                    use oxide_core::windows::What;
                    match (what, since) {
                        (What::SiteData, t) => self.loader.site_data_was_cleared(*t),
                        (What::Cache, _) => self.loader.net().cache_was_cleared(),
                        (What::History, _) => self.shell.browser.forget_closed(),
                    }
                }
                Word::ClearedSite(site) => self.loader.site_was_cleared(site),
                Word::Tabs(session) => {
                    self.shell.browser.take_in((**session).clone());
                    // (They are nowhere else by now.)
                    self.persist(true);
                    if self.capture.is_none() {
                        if self.window.is_minimized() == Some(true) {
                            self.window.set_minimized(false);
                        }
                        self.window.focus_window();
                    }
                }
                Word::Take(_) => {}
                Word::Download(order) => {
                    use oxide_core::windows::Order;
                    let list = self.loader.downloads();
                    match *order {
                        Order::Cancel(id) => list.cancel(id),
                        Order::Retry(id) => list.retry(id),
                        Order::Forget(id) => list.forget(id),
                        Order::ForgetSince(t) => list.forget_since(t),
                    }
                    self.show_downloads();
                    self.persist(false);
                }
            }
        }
        // (A window that is put away may not get to paint, and the page loads all the same.)
        self.dispatch_loads();
        !words.is_empty()
    }

    fn download_action(&mut self, a: crate::downloads::DownloadAction, event_loop: &ActiveEventLoop) {
        use crate::downloads::DownloadAction as D;
        let list = self.loader.downloads().clone();
        let a = match a.id().filter(|id| id.elsewhere().is_some()) {
            Some(id) => match self.download_elsewhere(a, id) {
                Some(a) => a,
                None => return self.window.request_redraw(),
            },
            None => a,
        };
        let panel = &mut self.shell.downloads;
        match a {
            D::Allow(id) => list.allow(id),
            D::AllowAs(id, None) => return self.ask_place(id, false),
            D::AllowAs(id, Some(path)) => panel.misplaced = (!list.allow_as(id, &path, false)).then_some(id),
            D::Cancel(id) => list.cancel(id),
            D::Retry(id) => list.retry(id),
            D::Forget(id) => list.forget(id),
            D::ForgetAll => {
                list.forget_since(None);
                if let Some(Err(e)) = self.profile.as_mut().map(|p| p.forget_downloads(None)) {
                    tracing::warn!(error = %e, "couldn't clear other windows' downloads");
                }
            }
            D::Open(id) | D::Run(id) | D::Reveal(id) if list.file_of(id).is_none() => {
                panel.gone.insert(id);
                panel.confirm = None;
            }
            D::Open(id) => {
                if !list.open(id, false) {
                    panel.confirm = Some(id);
                }
            }
            D::Run(id) => {
                // Only what was asked about.
                if panel.confirm.take() == Some(id) {
                    list.open(id, true);
                }
            }
            D::Reveal(id) => {
                list.reveal(id);
            }
            D::Quit => return self.close(event_loop, true),
        }
        self.show_downloads();
        self.window.request_redraw();
    }

    /// Does something with a download of another window. If that one is gone, the download is
    /// this one's now, and what is still to be done with it is returned.
    fn download_elsewhere(
        &mut self,
        a: crate::downloads::DownloadAction,
        id: oxide_core::downloads::DownloadId,
    ) -> Option<crate::downloads::DownloadAction> {
        use crate::downloads::DownloadAction as D;
        use oxide_core::downloads::{self, State};
        use oxide_core::windows::Order;
        let (win, no) = id.elsewhere()?;
        let order = match a {
            D::Cancel(_) => Order::Cancel(no),
            D::Retry(_) => Order::Retry(no),
            D::Forget(_) => Order::Forget(no),
            _ => {
                // Its file is there for all.
                let panel = &mut self.shell.downloads;
                let item = panel.items.iter().find(|i| i.id == id && i.state == State::Done);
                let Some(path) = item.and_then(|i| i.path.clone()).filter(|p| p.is_file()) else {
                    panel.gone.insert(id);
                    panel.confirm = None;
                    return None;
                };
                match a {
                    D::Open(_) if !downloads::open_file(&path, false) => panel.confirm = Some(id),
                    // Only what was asked about.
                    D::Run(_) if panel.confirm.take() == Some(id) => drop(downloads::open_file(&path, true)),
                    D::Reveal(_) => downloads::reveal_file(&path),
                    _ => {}
                }
                return None;
            }
        };
        match self.profile.as_mut()?.order(win, order) {
            Ok(items) => {
                self.prefs.elsewhere.retain(|i| !items.iter().any(|n| n.id == i.id));
                let numbers = self.loader.downloads().restore(items);
                numbers.into_iter().find(|(old, _)| *old == id).map(|(_, new)| a.with(new))
            }
            Err(e) => {
                tracing::warn!(error = %e, "couldn't tell another window what to do with a download");
                None
            }
        }
    }

    fn update_action(&mut self, a: crate::updates::UpdateAction, event_loop: &ActiveEventLoop) {
        use crate::updates::UpdateAction as A;
        let bar = &mut self.shell.update;
        // What closes a message says nothing about the new version.
        let told = bar.problem.take().is_some() || bar.note.take().is_some();
        let Some(updates) = bar.updates.clone() else { return };
        match a {
            A::Later => {
                if !told {
                    bar.asked = false;
                    bar.later = Some(updates.state());
                }
            }
            A::Get => {
                bar.asked = true;
                updates.get();
            }
            A::News(v) => {
                (bar.asked, bar.later) = (false, Some(updates.state()));
                self.shell.browser.open_tab(&oxide_core::updates::news_page(v));
            }
            A::Silent => drop(self.shell.settings.set("updates.news", "0")),
            A::Restart => {
                if self.loader.downloads().active() > 0 {
                    bar.problem = Some("Files are still downloading.".into());
                    self.shell.downloads.open = true;
                    return;
                }
                bar.asked = false;
                // (The new version can't be put in place before they have closed.)
                start::open_again();
                self.close_all(event_loop, true, Duration::from_secs(3));
            }
        }
    }

    fn menu_action(&mut self, tab: TabId, act: crate::page_menu::MenuAction) {
        use crate::page_menu::MenuAction as M;
        self.shell.page_menu = None;
        let Some((_, page)) = self.shell.page_of(tab) else { return };
        match act {
            M::OpenInTab(url) => {
                let new = self.shell.browser.open_tab_for(url.as_str(), Some(page.site()));
                self.clicks.led(&self.shell, new, Some(Instant::now()), false);
            }
            M::Save(url) => {
                self.loader.downloads().get(url, None, &page.asker, oxide_core::frames::is_frame(tab), true);
            }
            M::SaveAs(url) => {
                self.loader.downloads().get_as(url, &page.asker, oxide_core::frames::is_frame(tab));
            }
            M::Copy(url) => set_clipboard(url.as_str()),
            M::SavePage => self.save_page(self.shell.frames.root_of(tab)),
            M::Reload => self.shell.browser.reload(self.shell.frames.root_of(tab)),
            M::LooksWrong => self.looks_wrong = Some(self.shell.frames.root_of(tab)),
        }
    }

    /// Keeps the picture and the text of a page on this computer. Nothing is sent.
    fn keep_what_looks_wrong(&mut self, tab: TabId, picture: Option<(u32, u32, Vec<u8>)>) {
        let (Some(t), Some((_, page)), Some((w, h, rgba))) = (self.shell.browser.tab_any(tab), self.shell.page_of(tab), picture) else {
            return;
        };
        let pane = self.shell.panes.iter().find(|p| p.0 == tab).map(|p| p.1);
        let scale = self.gfx.scale();
        let whole = self.gfx.logical_size();
        let part = pane.map(|r| r.intersect(&Rect::new(0.0, 0.0, whole.0, whole.1)));
        let wrong = crate::looks_wrong::LooksWrong {
            address: t.url().to_owned(),
            title: t.title.clone(),
            size: part.map_or(whole, |r| (r.w, r.h)),
            scale,
            zoom: self.shell.zoom_of(tab),
            scroll: self.shell.page_scroll.get(&tab).copied().unwrap_or(0.0),
            picture: (w, h, rgba, part.map(|r| [r.x, r.y, r.w, r.h].map(|n| (n * scale).round().max(0.0) as u32))),
            page: page.clone(),
        };
        let dir = self.loader.downloads().dir();
        let said = match dir.ok_or_else(|| anyhow::anyhow!("there is no downloads folder")).and_then(|d| wrong.save(&d)) {
            Ok(at) => format!("Kept in {}. Nothing was sent.", at.display()),
            Err(e) => format!("This couldn't be kept: {e}"),
        };
        self.shell.said = Some((said, Instant::now()));
        self.window.request_redraw();
    }

    /// Saves the page of a tab where the user says: with its pictures and styles, or if it is
    /// a file of another type, as its server sends it.
    fn save_page(&mut self, tab: TabId) {
        let (Some(t), Some((_, page))) = (self.shell.browser.tab_any(tab), self.shell.page_of(tab)) else { return };
        let Some(url) = oxide_net::Url::parse(t.url()).ok().filter(|u| matches!(u.scheme(), "http" | "https")) else { return };
        let list = self.loader.downloads();
        if page.content_type.to_ascii_lowercase().contains("html") {
            list.save_whole(oxide_core::downloads::Whole::of(&page), &t.title);
        } else {
            list.save_page(url, "", false, t.place(t.cursor).asked_by);
        }
    }

    /// Deletes all that one site keeps.
    fn clear_site(&mut self, site: &str) {
        self.loader.clear_site(site);
        if let Some(Err(e)) = self.profile.as_mut().map(|p| p.tell_cleared_site(site)) {
            tracing::warn!(error = %e, "couldn't tell other windows what was cleared");
        }
    }

    /// Carries out the "Clear browsing data" sheet's choice. `last`: the browser ends, and what
    /// goes has to be gone before.
    fn clear_browsing_data(&mut self, choice: crate::clear_data::ClearData, last: bool) {
        let since = choice.range.since(std::time::SystemTime::now());
        let mut history_later = None;
        if choice.history {
            // Nothing of it may come back with a closed tab.
            self.shell.browser.forget_closed();
            self.loader.downloads().forget_since(since);
            match self.profile.as_mut() {
                Some(profile) => {
                    // Record pending visits first, so the range covers them too.
                    let mut changes = self.shell.browser.take_profile_changes();
                    // As the browser ends it goes at once; else a few at a time, on a thread
                    // of its own, and the window goes on.
                    if last {
                        changes.push(oxide_core::ProfileChange::ClearHistory { since });
                    }
                    if let Err(e) = profile.apply(&changes) {
                        tracing::warn!(error = %e, "couldn't clear history");
                        // (A visit kept for later would get the time it is saved at, and stay.)
                        changes.retain(|c| !matches!(c, oxide_core::ProfileChange::Visit(_)));
                        self.shell.browser.keep_profile_changes(changes);
                    }
                    // (After the visits that were pending are written: they are of before.)
                    let later = if last { None } else { profile.order_clearing(since).ok() };
                    if !last && later.is_none() {
                        let all = oxide_core::ProfileChange::ClearHistory { since };
                        if profile.apply(std::slice::from_ref(&all)).is_err() {
                            self.shell.browser.keep_profile_changes(vec![all]);
                        }
                    }
                    self.shell.browser.history = profile.history().unwrap_or_default();
                    self.shell.browser.bookmarks = profile.bookmarks().unwrap_or_else(|_| self.shell.browser.bookmarks.clone());
                    // Windows that aren't open have some of it, too, and the list of downloads is
                    // that of all.
                    let told = if self.prefs.forget_past { Ok(()) } else { profile.forget_downloads(since) };
                    if let Err(e) = told.and_then(|()| profile.forget_others(since, self.prefs.forget_past)) {
                        tracing::warn!(error = %e, "couldn't clear what other windows left");
                    }
                    if let Some((from, until)) = later {
                        // What the user sees of it goes now.
                        self.shell.browser.history.retain(|h| h.last < from);
                        history_later = Some((from, until));
                    }
                }
                // Without a profile there are no visit times: clear it all.
                None => self.shell.browser.clear_history(),
            }
            self.show_downloads();
            self.shell.history_page.changed();
        }
        // The cache is large: emptying it takes long enough to be seen, too.
        let cache_later = choice.cache && !last && self.profile.is_some();
        if history_later.is_some() || cache_later {
            self.clear_apart(history_later, cache_later, since);
        }
        let net = self.loader.net();
        if choice.cache && !cache_later {
            match since {
                Some(t) => net.clear_cache_since(t),
                None => net.clear_cache(),
            }
        }
        if choice.cookies {
            match since {
                Some(t) => net.clear_cookies_since(t),
                None => net.clear_cookies(),
            }
            match since {
                _ if last => self.loader.clear_site_data_now(since),
                Some(t) => self.loader.clear_site_data_since(t),
                None => self.loader.clear_site_data(),
            }
        }
        if choice.passwords && !self.shell.private {
            let from = since.map(|t| t.duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64));
            self.password_action(crate::passwords::PasswordAction::Page(crate::passwords::hub::Do::Clear(from)));
        }
        // Other windows have some of it in memory.
        if let Some(p) = self.profile.as_mut() {
            use oxide_core::windows::What;
            // (Of the cache, the thread that empties it says so.)
            let cleared = [(What::Cache, choice.cache && !cache_later), (What::SiteData, choice.cookies), (What::History, choice.history)];
            for (what, _) in cleared.into_iter().filter(|w| w.1) {
                if let Err(e) = p.tell_cleared(what, since) {
                    tracing::warn!(error = %e, "couldn't tell other windows what was cleared");
                }
            }
        }
        self.shell.palette.invalidate();
        tracing::info!(?choice, "browsing data cleared");
    }

    /// Goes on with what a browser that ended had not cleared yet.
    fn go_on_clearing(&mut self) {
        for (from, until) in self.profile.as_ref().map(Profile::unfinished_clearings).unwrap_or_default() {
            let since = u64::try_from(from).ok().map(|ms| std::time::UNIX_EPOCH + Duration::from_millis(ms));
            self.clear_apart(Some((from, until)), false, since);
        }
    }

    /// Moves a tab or a group to another window: the one under the pointer or, by menu, the
    /// one used last (`other`), and else a new one. It goes from here only once it is there.
    fn move_to_window(&mut self, what: crate::arrange::Dragged, to: WindowFor) {
        use crate::arrange::Dragged;
        use oxide_core::Moved;
        if self.shell.private {
            return;
        }
        let what = match what {
            Dragged::Tab(t) => Moved::Tab(t),
            Dragged::Group(g) => Moved::Group(g),
        };
        let Some((session, tabs)) = self.shell.browser.parcel(what) else { return };
        let size = self.window.inner_size();
        let Some(profile) = self.profile.as_mut() else { return };
        let moved = (|| -> Result<bool, oxide_core::profile::ProfileError> {
            let (target, at) = match to {
                WindowFor::New => (None, None),
                WindowFor::Other => (profile.other_window()?, None),
                WindowFor::At(pid, x, y) => {
                    // (Let go over this window's own, which lies outside of it.)
                    if pid == std::process::id() {
                        return Ok(false);
                    }
                    (profile.window_of(pid)?, Some((x, y)))
                }
            };
            if let Some(to) = target {
                return profile.hand_tabs(to, &session);
            }
            let place = at.map(|(x, y)| Place { x: x - 100, y: y - 20, w: size.width as i32, h: size.height as i32, maximized: false });
            let id = profile.new_window_with(&session, place)?;
            let started = open_window(Another::Again(id));
            if !started {
                profile.unpark(id)?;
            }
            Ok(started)
        })();
        match moved {
            Ok(true) => {
                self.shell.browser.moved_away(&tabs);
                self.persist(true);
            }
            Ok(false) => {}
            Err(e) => tracing::warn!(error = %e, "couldn't move the tabs"),
        }
        self.window.request_redraw();
    }

    /// Empties what takes long to empty on a thread of its own: the history from and to the
    /// times given, and the cache. Other windows are told when it is gone.
    fn clear_apart(&mut self, history: Option<(i64, i64)>, cache: bool, since: Option<std::time::SystemTime>) {
        use oxide_core::windows::What;
        let net = self.loader.net().clone();
        let clear_cache = move || match since {
            Some(t) => net.clear_cache_since(t),
            None => net.clear_cache(),
        };
        let thread = self.profile.as_ref().and_then(|p| {
            let clear_cache = clear_cache.clone();
            p.apart(move |p| {
                if cache {
                    clear_cache();
                    if let Err(e) = p.tell_cleared(What::Cache, since) {
                        tracing::warn!(error = %e, "couldn't tell other windows what was cleared");
                    }
                }
                if let Some((from, until)) = history
                    && let Err(e) = p.clear_history_in_steps(from, until)
                {
                    tracing::warn!(error = %e, "couldn't clear the history; it goes on at the next start");
                }
            })
        });
        match thread {
            Some(t) => self.clearing.push(t),
            // No thread: here and now, then.
            None => {
                if cache {
                    clear_cache();
                    let _ = self.profile.as_mut().map(|p| p.tell_cleared(What::Cache, since));
                }
                if let (Some((from, until)), Some(p)) = (history, self.profile.as_mut())
                    && let Err(e) = p.clear_history_in_steps(from, until)
                {
                    tracing::warn!(error = %e, "couldn't clear the history");
                }
            }
        }
    }

    /// Records history/bookmark changes right away, and saves the open session at most
    /// every 2 seconds (`force`: now, e.g. on exit). Unchanged sessions aren't rewritten.
    /// Returns when to save what is left for later.
    /// Looks where the window is, once it has moved. Not from what the events say: a window
    /// that is maximized hears of its new place before it is known to be that.
    fn note_place(&mut self) {
        if !std::mem::take(&mut self.place_moved) || self.maximize_later || self.shell.private || is_unseen() {
            return;
        }
        if self.window.is_minimized() == Some(true) || self.window.fullscreen().is_some() {
            return;
        }
        let maximized = self.window.is_maximized();
        // (Maximized, it keeps the place it had before.)
        let normal = if maximized {
            self.place
        } else {
            let size = self.window.inner_size();
            let at = self.window.outer_position().ok();
            at.map(|at| Place { x: at.x, y: at.y, w: size.width as i32, h: size.height as i32, maximized: false })
        };
        let new = normal.map(|p| Place { maximized, ..p });
        if new != self.place {
            (self.place, self.place_unsaved) = (new, true);
        }
    }

    fn store_place(&mut self) {
        // (Without a profile there is nothing to wake up for.)
        self.place_unsaved &= self.profile.is_some();
        if let (true, Some(p), Some(profile)) = (self.place_unsaved, self.place, &self.profile) {
            profile.set_place(p);
            self.place_unsaved = false;
        }
    }

    fn persist(&mut self, force: bool) -> Option<Instant> {
        // (Not at every step of a window that is being dragged.)
        if force || self.place_stored.elapsed() >= Duration::from_secs(1) {
            self.place_stored = Instant::now();
            self.store_place();
        }
        if self.shell.private {
            return self.persist_marks(force);
        }
        let profile = self.profile.as_mut()?;
        let retry = self.save_again.filter(|t| !force && Instant::now() < *t);
        let changes = if retry.is_some() { Vec::new() } else { self.shell.browser.take_profile_changes() };
        // Other windows keep what they closed in memory: history the user deletes here is
        // not to come back through it.
        use oxide_core::ProfileChange;
        let forgot = changes.iter().any(|c| matches!(c, ProfileChange::Forget(_) | ProfileChange::ForgetDay(_)));
        match profile.apply(&changes) {
            Ok(now) => {
                if forgot && let Err(e) = profile.tell_cleared(oxide_core::windows::What::History, None) {
                    tracing::warn!(error = %e, "couldn't tell other windows what was deleted");
                }
                if retry.is_none() {
                    self.save_again = None;
                }
                if !changes.is_empty() {
                    // (It reads what is stored, which only now has these.)
                    self.shell.history_page.changed();
                }
                // As they are with what other windows did.
                if let Some(b) = now.bookmarks {
                    self.shell.browser.bookmarks = b;
                    self.shell.bookmarks_page.changed();
                }
                if let Some(h) = now.history {
                    self.shell.browser.history = h;
                    self.shell.history_page.changed();
                    self.shell.palette.invalidate();
                    self.window.request_redraw();
                }
            }
            Err(e) => {
                tracing::warn!(error = %e, "couldn't save history or bookmarks");
                self.shell.browser.keep_profile_changes(changes);
                self.save_again = Some(Instant::now() + Duration::from_secs(5));
            }
        }
        let saved = self.downloads_saved;
        if retry.is_none()
            && let Some(items) = self.loader.downloads().changed_since(&mut self.downloads_saved)
            && let Err(e) = profile.save_downloads(&items)
        {
            tracing::warn!(error = %e, "couldn't save the list of downloads");
            self.downloads_saved = saved;
            self.save_again = self.save_again.or(Some(Instant::now() + Duration::from_secs(5)));
        }
        let due = self.last_save + Duration::from_secs(2);
        let now = Instant::now();
        if !force && now < due {
            return Some(due);
        }
        self.last_save = now;
        let mut session = self.shell.browser.session();
        if self.prefs.forget_past {
            session.forget_past();
        }
        if let Err(e) = profile.save_session(&session) {
            tracing::warn!(error = %e, "couldn't save the session");
        }
        self.save_again
    }

    /// All that a private window keeps: what the user did to the bookmarks.
    fn persist_marks(&mut self, force: bool) -> Option<Instant> {
        if let Some(t) = self.save_again.filter(|t| !force && Instant::now() < *t) {
            return Some(t);
        }
        self.save_again = None;
        let mut changes = self.shell.browser.take_profile_changes();
        changes.retain(|c| matches!(c, oxide_core::ProfileChange::Marks(_)));
        match self.base.as_mut()?.apply(&changes) {
            Ok(now) => {
                if let Some(b) = now.bookmarks {
                    self.shell.browser.bookmarks = b;
                    self.shell.bookmarks_page.changed();
                }
            }
            Err(e) => {
                tracing::warn!(error = %e, "couldn't save bookmarks");
                self.shell.browser.keep_profile_changes(changes);
                self.save_again = Some(Instant::now() + Duration::from_secs(5));
            }
        }
        self.save_again
    }

    /// Tells pages about the wheel, and about their elements that scrolled.
    fn route_scrolling(&mut self) {
        use oxide_core::script::{HostMsg, Modifiers};
        let m = self.modifiers;
        let mods = Modifiers { shift: m.shift_key(), ctrl: m.control_key(), alt: m.alt_key(), meta: m.super_key() };
        for w in self.shell.scrolling.take_wheels() {
            self.loader.send(w.page, HostMsg::Wheel { node: w.node, delta: w.delta, mods, id: w.id });
        }
        for (tab, node, (x, y)) in self.shell.scrolling.take_changed() {
            self.loader.send(tab, HostMsg::ElementScroll(node, x, y));
        }
    }

    /// Sends pointer state to page threads: hover changes (and leaving the page), presses
    /// and releases. A press in a page gives it keyboard focus; a press elsewhere takes it.
    fn route_page_input(&mut self, events: Vec<Action>, pressed: bool) {
        use oxide_core::script::HostMsg;
        let mut pressed_page = None;
        // What the pointer is over comes first: the other events are about that.
        let hovered = events.iter().rev().find_map(|a| match a {
            Action::PageInput { tab, event: PageEvent::Hover(n) } => Some((*tab, *n)),
            _ => None,
        });
        if hovered != self.page_hover {
            if let Some((old, _)) = self.page_hover
                && hovered.is_none_or(|(t, _)| t != old)
            {
                self.loader.send(old, HostMsg::PointerMove(None));
            }
            if let Some((tab, n)) = hovered {
                self.loader.send(tab, HostMsg::PointerMove(n));
            }
            self.page_hover = hovered;
        }
        for a in events {
            let Action::PageInput { tab, event } = a else { continue };
            match event {
                PageEvent::Hover(_) => {}
                PageEvent::Pointer(x, y) => {
                    if self.page_pointer != Some((tab, x, y)) {
                        self.page_pointer = Some((tab, x, y));
                        self.loader.send(tab, HostMsg::PointerPos(x, y));
                    }
                }
                PageEvent::Down(n, button) => {
                    if button == 0 {
                        pressed_page = Some(tab);
                    }
                    self.clicks.button(&self.shell, tab, button);
                    if button == 0
                        && let (Some(n), Some((nav, _))) = (n, self.shell.page_of(tab))
                    {
                        self.shell.passwords.came(tab, nav, Some(n));
                    }
                    if button == 2 {
                        self.page_menu_at = self.input.mouse.map(|m| (tab, Instant::now(), m));
                    }
                    self.loader.send(tab, HostMsg::PointerDown(n, button));
                }
                PageEvent::Up(n, button) => {
                    self.loader.send(tab, HostMsg::PointerUp(n, button));
                }
                PageEvent::Select(ends) => {
                    let ends = ends.map(|(a, b)| ((a.node, a.at), (b.node, b.at)));
                    self.loader.send(tab, HostMsg::Selection(ends));
                }
                PageEvent::Caret(node, caret, extend) => {
                    self.loader.send(tab, HostMsg::Caret { node, caret, extend });
                }
            }
        }
        // (A press on the list of passwords leaves the page the keyboard.)
        if pressed && !self.password_press(pressed_page) {
            self.page_focus = pressed_page;
            if pressed_page.is_some() {
                // Typing now goes to the page, not to a chrome control.
                self.ui_state.focus = None;
                self.ui_state.focus_visible = false;
            }
        }
    }

    /// The user types in the page: what is in that field is theirs.
    fn typed_in(&mut self, tab: TabId) {
        if let Some((nav, page)) = self.shell.page_of(tab)
            && let Some(node) = page.form.focus
        {
            self.shell.passwords.typed_in(tab, nav, node);
        }
    }

    /// Forwards a key to the focused page, if any. Returns whether it was sent.
    /// The page keys go to, see [`Shell::key_target`].
    fn key_target(&self) -> Option<TabId> {
        self.shell.key_target(self.page_focus)
    }

    fn page_key(&mut self, event: &KeyEvent, down: bool) -> bool {
        self.page_key_press(&event.logical_key, event.physical_key, event.text.as_deref(), event.repeat, self.modifiers, down)
    }

    fn page_key_press(
        &mut self,
        logical_key: &Key,
        physical_key: PhysicalKey,
        text: Option<&str>,
        repeat: bool,
        mods: ModifiersState,
        down: bool,
    ) -> bool {
        let heard = if down { None } else { self.page_keys.remove(&physical_key) };
        let Some(tab) = self.key_target() else { return false };
        let page = self.shell.page_of(tab).map(|(nav, _)| (tab, nav));
        // A page hears that a key was let go only if it heard that it was pressed.
        if !down && (heard.is_none() || heard != page) || self.page_covered() || self.ui_state.focus.is_some() {
            return false;
        }
        if let Some(page) = page.filter(|_| down) {
            self.page_keys.insert(physical_key, page);
        }
        // A key that is held doesn't say it again and again.
        if down && !repeat && acts(logical_key, text) {
            // Shortcuts are for the browser or for what is typed, not for files.
            let shortcut = (mods.control_key() || mods.alt_key() || mods.super_key()) && !types(text);
            self.clicks.key(&self.shell, tab, !shortcut);
            if let Some((_, nav)) = page.filter(|_| *logical_key == Key::Named(NamedKey::Tab)) {
                self.shell.passwords.came(tab, nav, None);
            }
            self.typed_in(tab);
        }
        if let Key::Named(NamedKey::ArrowUp | NamedKey::ArrowDown | NamedKey::Home | NamedKey::End) = logical_key
            && let Some((node, rows)) = self.shell.rows_at_caret(tab)
        {
            self.loader.send(tab, oxide_core::script::HostMsg::Rows(node, rows));
        }
        let key = oxide_core::script::KeyInput {
            key: match (logical_key, text) {
                (Key::Character(s), _) => s.to_string(),
                (Key::Named(NamedKey::Space), _) => " ".into(),
                (Key::Named(n), _) => format!("{n:?}"),
                // Injected or composed input (IME, on-screen keyboards) may carry text
                // without an identified key: the text is the best `key` there is.
                (_, Some(t)) if !t.is_empty() && !t.chars().any(char::is_control) => t.to_string(),
                _ => "Unidentified".into(),
            },
            code: match physical_key {
                PhysicalKey::Code(c) => format!("{c:?}"),
                PhysicalKey::Unidentified(_) => String::new(),
            },
            text: text.map(str::to_string),
            mods: oxide_core::script::Modifiers {
                shift: mods.shift_key(),
                ctrl: mods.control_key(),
                alt: mods.alt_key(),
                meta: mods.super_key(),
            },
            repeat,
        };
        if down && (key.mods.ctrl || key.mods.meta) && matches!(key.key.to_ascii_lowercase().as_str(), "c" | "x") {
            self.copy_request = Some((tab, Instant::now()));
        }
        self.loader.send(tab, oxide_core::script::HostMsg::Key { down, key })
    }

    /// The pointer selection in the focused page (or frame), if any.
    fn page_selection_text(&self) -> Option<String> {
        let tab = self.key_target()?;
        let list = &self.shell.layouts.get(&tab)?.list;
        self.shell.selections.get(&tab)?.text(list, &self.shell.page_of(tab)?.1)
    }

    fn apply(&mut self, action: Action, event_loop: &ActiveEventLoop) {
        // (A page that loads again has what was just set.)
        self.apply_settings();
        // Page clicks need the loader (script threads), which the shell doesn't own.
        let action = match action {
            Action::Arrange(crate::arrange::Do::ToWindow(what, other)) => {
                self.shell.arrange.menu = None;
                self.move_to_window(what, if other { WindowFor::Other } else { WindowFor::New });
                return;
            }
            Action::Arrange(crate::arrange::Do::Tear(what)) => {
                if let Some((pid, x, y)) = under_pointer() {
                    self.move_to_window(what, WindowFor::At(pid, x, y));
                }
                return;
            }
            // (A menu may open with it, which offers another window if there is one.)
            Action::Arrange(what) if !matches!(what, crate::arrange::Do::Grab(..) | crate::arrange::Do::Drop(..)) => {
                let open = self.profile.as_mut().is_some_and(|p| p.other_window().is_ok_and(|w| w.is_some()));
                self.shell.arrange.other_window = open;
                Action::Arrange(what)
            }
            Action::PageGeometry { tab, nav, list: crate::shell::LayoutRef(list) } => {
                // Once per layout: each element's border box (the union of its regions).
                let (at, now) = (std::sync::Arc::as_ptr(&list) as usize, Instant::now());
                let last = self.geometry_sent.get(&tab).filter(|l| l.0 == nav);
                if last.is_none_or(|l| l.2 != at) {
                    // While the same document animates, scripts don't hear of every step.
                    if let Some(l) = last.filter(|l| l.1 == list.revision && now < l.3 + GEOMETRY_PACE) {
                        let due = l.3 + GEOMETRY_PACE;
                        self.geometry_due = Some(self.geometry_due.map_or(due, |d| d.min(due)));
                        return;
                    }
                    self.geometry_sent.insert(tab, (nav, list.revision, at, now));
                    let msg = oxide_core::script::HostMsg::Layout {
                        revision: list.revision,
                        pictures: list.pictures,
                        geometry: list.geometry.clone(),
                        width: list.width,
                        height: list.height,
                    };
                    self.loader.send(tab, msg);
                }
                return;
            }
            Action::PageScroll { tab, nav, x, y } => {
                let key = (nav, x.round() as i64, y.round() as i64);
                if self.scroll_sent.insert(tab, key) != Some(key) {
                    self.loader.send(tab, oxide_core::script::HostMsg::Scroll(x.round(), y.round()));
                }
                return;
            }
            Action::PageViewport { tab, nav, width, height } => {
                // Once per page and size: the page reports its old media until restyled.
                let media = self.media_for(tab, width, height);
                let has = self.shell.page_of(tab).is_some_and(|(_, p)| p.media == media);
                if self.viewports.insert(tab, (nav, media)) != Some((nav, media)) && !has {
                    self.loader.set_viewport(tab, media);
                }
                if !oxide_core::frames::is_frame(tab) {
                    let zoom = self.shell.zoom_of(tab);
                    self.last_viewport = Some((width * zoom, height * zoom));
                }
                return;
            }
            Action::Settings(a) => return self.settings_action(a),
            Action::Popups(a) => return self.popup_action(a),
            Action::Question(a) => {
                let done = crate::questions::answer(&mut self.shell, a);
                return self.site_done(done);
            }
            Action::Password(a) => return self.password_action(a),
            Action::AllowPlain(tab) => return self.allow_plain(tab),
            Action::Download(a) => return self.download_action(a, event_loop),
            Action::MarkFile(a) => return self.mark_file(a),
            Action::Shield(a) => return self.shield_action(a, event_loop),
            Action::Update(a) => return self.update_action(a, event_loop),
            Action::PageMenu { tab, act } => return self.menu_action(tab, act),
            Action::ClearData(choice) => {
                self.clear_browsing_data(choice, false);
                return;
            }
            Action::DevTools(crate::devtools::DevToolsAction::Eval { tab, source }) => {
                if !self.loader.eval(tab, &source)
                    && let Some(log) = self.loader.devtools_log(tab)
                {
                    log.lock().console(
                        oxide_core::devtools::LogLevel::Error,
                        oxide_core::devtools::ConsoleSource::Browser,
                        "This page isn't running, so there is nothing to evaluate in.",
                    );
                }
                return;
            }
            Action::PageHang { tab, stop } => {
                if stop {
                    self.loader.stop(tab);
                } else {
                    self.loader.wait_for(tab);
                }
                return;
            }
            Action::SelectOption { tab, nav, node, index } => {
                self.tell_page((tab, nav), oxide_core::script::HostMsg::SelectOption { node, index });
                self.shell.select = None;
                return;
            }
            Action::Pick { tab, nav, node, value, done } => {
                self.tell_page((tab, nav), oxide_core::script::HostMsg::Picked { node, value: value.clone(), done });
                if done {
                    // The page has the keyboard again.
                    (self.ui_state.focus, self.ui_state.focus_visible) = (None, false);
                }
                Action::Pick { tab, nav, node, value, done }
            }
            Action::PageClick { tab, node, link, new_tab } => {
                // A click on a `<select>` opens its popup (the page still gets the click).
                if let Some(n) = node
                    && !self.prefs.asking
                    && self.shell.picker.is_none()
                    && self.shell.page_of(tab).is_some_and(|(_, p)| p.document.element(n).is_some_and(|e| &*e.name == "select"))
                {
                    self.shell.apply(Action::OpenSelect { tab, node: n }, Instant::now());
                }
                // Ctrl/Cmd-click opens the link in a new tab without running page scripts.
                if new_tab && link.is_some() {
                    Action::Navigate { tab, url: link.unwrap_or_default(), new_tab: true }
                } else if let Some(n) = node
                    && self.loader.send(tab, oxide_core::script::HostMsg::Click(n))
                {
                    // The script thread decides whether the link is followed.
                    return;
                } else if let Some(url) = link {
                    Action::Navigate { tab, url, new_tab: false }
                } else {
                    return;
                }
            }
            a => a,
        };
        // A link followed inside a frame loads in that frame.
        let action = match action {
            Action::Navigate { tab, url, new_tab: false }
                if oxide_core::frames::is_frame(tab) && oxide_core::external::external(&url).is_none() =>
            {
                if let Ok(u) = oxide_net::Url::parse(&url) {
                    self.shell.frames.navigate(tab, u, &mut self.loader);
                    self.clicks.followed(&self.shell, tab, tab);
                }
                return;
            }
            a => a,
        };
        // The user followed a link: it may be to a file.
        let followed = if let Action::Navigate { tab, new_tab, .. } = action { Some((tab, new_tab)) } else { None };
        if let Some(wa) = self.shell.apply(action, Instant::now()) {
            self.window_action(wa, event_loop);
        }
        if let Some((from, new_tab)) = followed {
            let to = if new_tab { self.shell.browser.workspace().active.unwrap_or(from) } else { from };
            self.clicks.followed(&self.shell, from, to);
        }
    }

    fn apply_and_draw(&mut self, action: Action, event_loop: &ActiveEventLoop) {
        self.apply(action, event_loop);
        self.window.request_redraw();
    }

    fn window_action(&mut self, wa: WindowAction, event_loop: &ActiveEventLoop) {
        match wa {
            WindowAction::Minimize => self.window.set_minimized(true),
            WindowAction::ToggleMaximize => self.window.set_maximized(!self.window.is_maximized()),
            WindowAction::Close => self.close(event_loop, false),
            WindowAction::SavePage => {
                if let Some(tab) = self.shell.browser.active_tab().map(|t| t.id) {
                    self.save_page(tab);
                }
            }
            WindowAction::FillPassword => drop(self.open_passwords()),
            WindowAction::New => {
                let _ = open_window(Another::New);
            }
            WindowAction::NewPrivate => {
                let _ = open_window(Another::Private);
            }
            WindowAction::CloseAll => self.close_all(event_loop, false, Duration::ZERO),
            WindowAction::ToggleFullscreen => {
                let fs = self.shell.zen.then_some(Fullscreen::Borderless(None));
                if self.capture.is_some() {
                    // Fullscreen would take over a screen; the size is what pages see of it.
                    let (w, h) = if fs.is_some() { (1920, 1080) } else { (1360, 860) };
                    let _ = self.window.request_inner_size(winit::dpi::PhysicalSize::new(w, h));
                } else {
                    self.window.set_fullscreen(fs);
                }
            }
        }
        self.window.request_redraw();
    }

    fn logical(&self, p: PhysicalPosition<f64>) -> Point {
        let s = self.gfx.scale();
        Point::new(p.x as f32 / s, p.y as f32 / s)
    }

    /// Turns the input method on while a page's text field (not a password) has the
    /// keyboard, and keeps its window at the field's caret.
    fn update_ime(&mut self) {
        if self.ui_state.editing.is_none() {
            self.ui_state.preedit.clear();
        }
        // The address field is over all others.
        let palette = self.shell.palette.open.then(|| self.shell.palette.caret.get());
        let own = palette.or(self.ui_state.editing.map(|e| e.caret)).map(|r| (None, r));
        let target = own.or_else(|| self.page_ime().map(|(tab, r)| (Some(tab), r)));
        if target.map(|t| t.0) != self.ime.map(|t| t.0) {
            self.window.set_ime_allowed(target.is_some());
        }
        if let Some((_, r)) = target
            && self.ime.is_none_or(|(_, old)| old != r)
        {
            self.window.set_ime_cursor_area(winit::dpi::LogicalPosition::new(r.x, r.y), LogicalSize::new(r.w, r.h));
        }
        self.ime = target;
    }

    /// Something of the window is over the page that has the keyboard.
    fn page_covered(&self) -> bool {
        self.shell.palette.open || self.shell.arrange.is_open() || self.shell.bar_menu.is_some() || self.shell.clear_data.open
    }

    /// The page whose text field has the keyboard, and where its caret is.
    fn page_ime(&self) -> Option<(TabId, oxide_gfx::Rect)> {
        let s = &self.shell;
        let other = s.select.is_some()
            || s.picker.is_some()
            || s.page_menu.is_some()
            || s.devtools.input_focused
            || s.settings_page.is_recording()
            || self.page_covered();
        self.key_target().filter(|_| !other && self.ui_state.focus.is_none()).and_then(|tab| {
            let (_, page) = self.shell.page_of(tab)?;
            let f = page
                .form
                .focus
                .filter(|&f| oxide_html::form::is_text_field(&page.document, f) && !oxide_html::form::is_password(&page.document, f))?;
            let (frame, scroll) = *self.shell.views.get(&tab)?;
            let (left, scroll) = scroll;
            let field = self.shell.layouts.get(&tab)?.list.field(f).cloned()?;
            // (The page's process says where the caret is: any number.)
            let caret = page.form.caret.saturating_add(page.form.preedit.as_ref().map_or(0, |p| p.chars().count()));
            let r = field.caret_rect(caret).unwrap_or(field.rect);
            let r = self.shell.with_scrolled(tab, |list, s| list.geometry.placed(field.space, s).bounds(r))?;
            let at = self.shell.on_tab(tab, oxide_gfx::Rect::new(frame.x + r.x - left, frame.y + r.y - scroll, r.w, r.h));
            Some((tab, at.zoomed(self.shell.zoom_of(tab))))
        })
    }

    /// Input method events go to the page that has the keyboard: the composition shows
    /// in its field, and committed text is inserted.
    fn on_ime(&mut self, ime: winit::event::Ime) {
        use oxide_core::script::HostMsg;
        let Some((tab, _)) = self.ime else { return };
        let Some(tab) = tab else {
            if self.shell.palette.open {
                let pal = &mut self.shell.palette;
                pal.preedit.clear();
                match ime {
                    winit::event::Ime::Preedit(text, _) => pal.preedit = text,
                    winit::event::Ime::Commit(text) => pal.insert(&text),
                    _ => {}
                }
                self.window.request_redraw();
                return;
            }
            match ime {
                winit::event::Ime::Preedit(text, _) => self.ui_state.preedit = text,
                winit::event::Ime::Commit(text) => {
                    self.ui_state.preedit.clear();
                    self.input.keys.push(EditKey::Insert(text));
                }
                _ => self.ui_state.preedit.clear(),
            }
            self.window.request_redraw();
            return;
        };
        match ime {
            winit::event::Ime::Preedit(text, _) => {
                self.loader.send(tab, HostMsg::Composition((!text.is_empty()).then_some(text)));
            }
            winit::event::Ime::Commit(text) => {
                self.typed_in(tab);
                self.loader.send(tab, HostMsg::Text(text));
            }
            winit::event::Ime::Disabled => {
                self.loader.send(tab, HostMsg::Composition(None));
            }
            winit::event::Ime::Enabled => {}
        }
        self.window.request_redraw();
    }

    fn on_cursor(&mut self, position: PhysicalPosition<f64>) {
        let m = self.logical(position);
        self.input.mouse = Some(m);
        self.input.mouse_moved = true;
        self.edge = self.resize_edge(m);
        self.update_cursor();
        self.window.request_redraw();
    }

    /// Borderless windows resize from an invisible band along their edges.
    fn resize_edge(&self, m: Point) -> Option<ResizeDirection> {
        if self.shell.maximized || self.shell.zen || self.shell.native_traffic_lights {
            return None;
        }
        let (w, h) = self.gfx.logical_size();
        let e = Sizes::DEFAULT.window_edge;
        let (l, r) = (m.x < e, m.x > w - e);
        let (t, b) = (m.y < e * 0.5, m.y > h - e);
        Some(match (t, b, l, r) {
            (true, _, true, _) => ResizeDirection::NorthWest,
            (true, _, _, true) => ResizeDirection::NorthEast,
            (_, true, true, _) => ResizeDirection::SouthWest,
            (_, true, _, true) => ResizeDirection::SouthEast,
            (true, ..) => ResizeDirection::North,
            (_, true, ..) => ResizeDirection::South,
            (_, _, true, _) => ResizeDirection::West,
            (_, _, _, true) => ResizeDirection::East,
            _ => return None,
        })
    }

    fn update_cursor(&mut self) {
        let icon = match self.edge {
            Some(ResizeDirection::East | ResizeDirection::West) => CursorIcon::EwResize,
            Some(ResizeDirection::North | ResizeDirection::South) => CursorIcon::NsResize,
            Some(ResizeDirection::NorthWest | ResizeDirection::SouthEast) => CursorIcon::NwseResize,
            Some(ResizeDirection::NorthEast | ResizeDirection::SouthWest) => CursorIcon::NeswResize,
            None => match self.outcome.cursor {
                CursorKind::Default => CursorIcon::Default,
                CursorKind::Text => CursorIcon::Text,
                CursorKind::ResizeEw => CursorIcon::EwResize,
                CursorKind::ResizeNs => CursorIcon::NsResize,
                CursorKind::Pointer => CursorIcon::Pointer,
                CursorKind::Grabbing => CursorIcon::Grabbing,
            },
        };
        if icon != self.cursor {
            self.cursor = icon;
            self.window.set_cursor(icon);
        }
    }

    fn on_mouse(&mut self, state: ElementState, button: MouseButton, event_loop: &ActiveEventLoop) {
        let pressed = state == ElementState::Pressed;
        match button {
            MouseButton::Left => {}
            MouseButton::Back if pressed => return self.apply_and_draw(Action::Run(Command::Back), event_loop),
            MouseButton::Forward if pressed => return self.apply_and_draw(Action::Run(Command::Forward), event_loop),
            MouseButton::Middle | MouseButton::Right => {
                self.input.other_buttons.push((if button == MouseButton::Right { 2 } else { 1 }, pressed));
                self.window.request_redraw();
                return;
            }
            _ => return,
        }
        if pressed {
            if let Some(dir) = self.edge {
                let _ = self.window.drag_resize_window(dir);
                return;
            }
            let clicks = self.clicks_near.press(Instant::now(), self.input.mouse);
            let double = clicks == 2;
            if self.outcome.in_drag_region && !self.shell.palette.open {
                if double {
                    self.window_action(WindowAction::ToggleMaximize, event_loop);
                } else {
                    let _ = self.window.drag_window();
                }
                return;
            }
            self.input.down = true;
            self.input.pressed = true;
            self.input.double_click = double;
            self.input.clicks = clicks;
        } else {
            self.input.down = false;
            self.input.released = true;
        }
        self.window.request_redraw();
    }

    fn on_key(&mut self, event: &KeyEvent, event_loop: &ActiveEventLoop) {
        self.press_with(&event.logical_key, event.physical_key, event.text.as_deref(), event.repeat, self.modifiers, event_loop);
    }

    fn press(&mut self, key: &Key, text: Option<&str>, mods: ModifiersState, event_loop: &ActiveEventLoop) {
        let physical = PhysicalKey::Unidentified(NativeKeyCode::Unidentified);
        self.press_with(key, physical, text, false, mods, event_loop);
        self.page_key_press(key, physical, text, false, mods, false);
    }

    fn press_with(
        &mut self,
        logical_key: &Key,
        physical_key: PhysicalKey,
        text: Option<&str>,
        repeat: bool,
        mods: ModifiersState,
        event_loop: &ActiveEventLoop,
    ) {
        let ctrl = mods.control_key() || mods.super_key();
        let alt = mods.alt_key();
        let shift = mods.shift_key();
        let char_key = match logical_key {
            Key::Character(s) => s.to_lowercase(),
            _ => String::new(),
        };
        self.window.request_redraw();
        let typed = text.is_some_and(|t| t.chars().any(|c| !c.is_control() && !c.is_ascii()));
        let chords = Chord::of_key(logical_key, physical_key, mods, typed);
        let cmd = keys::command(&self.shell.settings, &chords);

        if self.shell.palette.open {
            let rows = chrome::palette_visible_rows(self.gfx.logical_size().1, &self.shell.theme().tokens);
            let pal = &mut self.shell.palette;
            pal.opened_at = Instant::now(); // keep the caret solid while typing
            match logical_key {
                Key::Named(NamedKey::Escape) => pal.hide(),
                Key::Named(NamedKey::Enter) => {
                    // (Of all that was typed, also since the last picture.)
                    pal.refresh(&self.shell.browser, &self.shell.settings);
                    if let Some(a) = pal.selected_action() {
                        self.apply(Action::Palette(a), event_loop);
                    }
                }
                Key::Named(NamedKey::ArrowDown) => pal.move_selection(1, rows),
                Key::Named(NamedKey::ArrowUp) => pal.move_selection(-1, rows),
                Key::Named(NamedKey::Tab) => pal.move_selection(if shift { -1 } else { 1 }, rows),
                Key::Named(k @ (NamedKey::Backspace | NamedKey::Delete | NamedKey::ArrowRight | NamedKey::End)) => {
                    pal.refresh(&self.shell.browser, &self.shell.settings);
                    match k {
                        NamedKey::Backspace => pal.backspace(ctrl),
                        NamedKey::Delete if pal.completion.is_some() && pal.selected == 0 => pal.backspace(false),
                        NamedKey::Delete => {}
                        _ => drop(pal.accept()),
                    }
                }
                _ if ctrl && char_key == "a" => pal.select_all(),
                _ if matches!(cmd, Some(Command::Palette | Command::OpenAddress)) => pal.hide(),
                _ if !ctrl && !alt || (ctrl && alt) => {
                    // Ctrl+Alt is AltGr on many layouts; let its characters through.
                    if let Some(text) = text {
                        let typed: String = text.chars().filter(|c| !c.is_control()).collect();
                        if !typed.is_empty() {
                            pal.insert(&typed);
                        }
                    }
                }
                _ => {}
            }
            return;
        }

        // An open select popup takes the keys.
        if let Some(pop) = self.shell.select.as_mut() {
            match logical_key {
                Key::Named(NamedKey::ArrowDown) => pop.step(1),
                Key::Named(NamedKey::ArrowUp) => pop.step(-1),
                Key::Named(NamedKey::Enter | NamedKey::Space) => {
                    if let Some(a) = pop.choose() {
                        self.apply(a, event_loop);
                    }
                }
                Key::Named(NamedKey::Escape | NamedKey::Tab) => self.shell.select = None,
                _ => {}
            }
            return;
        }

        // So does an open picker.
        if let Some(picker) = &self.shell.picker {
            let close = picker.close();
            match logical_key {
                Key::Named(NamedKey::Escape) => self.apply(close, event_loop),
                Key::Named(NamedKey::Tab) => self.ui_state.cycle_focus(shift),
                key => {
                    let edits = self.ui_state.editing.is_some();
                    let edit = self.edit_key(logical_key, text, mods, &char_key).filter(|k| edits || is_way(k));
                    if let Some(k) = edit {
                        self.input.keys.push(k);
                    } else if matches!(key, Key::Named(NamedKey::Enter | NamedKey::Space)) && self.ui_state.focus_visible {
                        self.input.activate = true;
                    }
                }
            }
            return;
        }

        if let Some(menu) = self.shell.page_menu.as_mut() {
            match logical_key {
                Key::Named(NamedKey::ArrowDown) => menu.step(1),
                Key::Named(NamedKey::ArrowUp) => menu.step(-1),
                Key::Named(NamedKey::Enter | NamedKey::Space) => {
                    if let Some(a) = menu.choose() {
                        self.apply(a, event_loop);
                    }
                }
                _ => self.shell.page_menu = None,
            }
            return;
        }

        if let Some(menu) = self.shell.bar_menu.as_mut() {
            let marks = &self.shell.browser.bookmarks;
            match logical_key {
                Key::Named(NamedKey::ArrowDown) => menu.step(marks, 1),
                Key::Named(NamedKey::ArrowUp) => menu.step(marks, -1),
                Key::Named(NamedKey::ArrowLeft) => drop(menu.leave()),
                Key::Named(k @ (NamedKey::ArrowRight | NamedKey::Enter | NamedKey::Space)) => {
                    if let Some(a) = menu.choose(marks, *k == NamedKey::ArrowRight, ctrl) {
                        self.apply(a, event_loop);
                    }
                }
                Key::Named(NamedKey::Shift | NamedKey::Control | NamedKey::Alt | NamedKey::Super) => {}
                _ => self.shell.bar_menu = None,
            }
            self.window.request_redraw();
            return;
        }

        if self.arrange_key(logical_key, text, mods, shift, &char_key, event_loop) {
            return;
        }

        // The settings page listens for a new shortcut.
        if self.shell.settings_page.is_recording() {
            if *logical_key == Key::Named(NamedKey::Escape) {
                self.shell.settings_page.stop_recording();
            } else if let Some(c) = chords.into_iter().next() {
                self.shell.settings_page.pressed(&mut self.shell.settings, c);
            }
            return;
        }

        // The clear-data sheet is modal: Esc closes it, and keys never reach the page.
        if self.shell.clear_data.open {
            match logical_key {
                Key::Named(NamedKey::Escape) => self.shell.clear_data.open = false,
                Key::Named(NamedKey::Tab) => self.ui_state.cycle_focus(shift),
                Key::Named(NamedKey::Enter | NamedKey::Space) if self.ui_state.focus_visible => self.input.activate = true,
                _ => {}
            }
            return;
        }

        if self.password_key(logical_key, mods) {
            return;
        }

        // A text field of the window has the keyboard, or a slider that wants the arrows.
        // (Or the bar that looks for text will: it was just asked for.)
        if self.ui_state.editing.is_some() || self.shell.find.takes_keys() || self.shell.focus_search {
            if let Some(k) = self.edit_key(logical_key, text, mods, &char_key) {
                self.input.keys.push(k);
                return;
            }
        } else if self.ui_state.arrows.is_some()
            && let Some(k) = self.edit_key(logical_key, text, mods, "").filter(is_way)
        {
            self.input.keys.push(k);
            return;
        }

        if self.shell.shield.open && *logical_key == Key::Named(NamedKey::Escape) {
            self.shell.shield.open = false;
            return;
        }

        // Typing into the DevTools console.
        if self.shell.devtools.input_focused {
            let dt = &mut self.shell.devtools;
            match logical_key {
                Key::Named(NamedKey::Escape) => dt.input_focused = false,
                Key::Named(NamedKey::Enter) => {
                    if let Some(a) = crate::devtools::submit_input(&mut self.shell) {
                        self.apply(a, event_loop);
                    }
                }
                Key::Named(NamedKey::Backspace) => {
                    if ctrl {
                        let keep = dt.input.trim_end().rfind(' ').map_or(0, |i| i + 1);
                        dt.input.truncate(keep);
                    } else {
                        dt.input.pop();
                    }
                }
                Key::Named(NamedKey::ArrowUp) => dt.recall(true),
                Key::Named(NamedKey::ArrowDown) => dt.recall(false),
                Key::Named(NamedKey::F12) => dt.toggle(),
                _ if !ctrl && !alt || (ctrl && alt) => {
                    if let Some(text) = text {
                        dt.input.extend(text.chars().filter(|c| !c.is_control()));
                    }
                }
                _ => {}
            }
            return;
        }
        if self.shell.devtools.picking && matches!(logical_key, Key::Named(NamedKey::Escape)) {
            self.shell.devtools.picking = false;
            return;
        }

        // The menu of what the keyboard is at.
        let menu = *logical_key == Key::Named(NamedKey::ContextMenu) || shift && *logical_key == Key::Named(NamedKey::F10);
        if menu && self.ui_state.focus.is_some() && self.ui_state.focus_visible {
            self.input.menu = true;
            return;
        }

        if let Some(cmd) = cmd {
            self.apply(Action::Run(cmd), event_loop);
            return;
        }

        // Ctrl+C with text selected in the page (outside fields) copies it here.
        if ctrl
            && !alt
            && !shift
            && char_key == "c"
            && let Some(text) = self.page_selection_text()
        {
            set_clipboard(&text);
            return;
        }
        // Ctrl+V: the page gets the key, then the clipboard's text.
        if ctrl
            && !alt
            && char_key == "v"
            && let Some(tab) = self.key_target()
            && self.page_key_press(logical_key, physical_key, text, repeat, mods, true)
        {
            if let Some(text) = clipboard_text().filter(|t| !t.is_empty() && t.len() <= 16 << 20) {
                self.loader.send(tab, oxide_core::script::HostMsg::Paste(text));
            }
            return;
        }
        // A page that was clicked last gets the keys browser shortcuts didn't take.
        if self.page_key_press(logical_key, physical_key, text, repeat, mods, true) {
            if matches!(logical_key, Key::Named(NamedKey::Escape)) && self.shell.zen {
                self.apply(Action::Run(Command::ToggleZen), event_loop);
            }
            return;
        }

        // Keyboard focus traversal for the chrome.
        match logical_key {
            Key::Named(NamedKey::Tab) => self.ui_state.cycle_focus(shift),
            Key::Named(NamedKey::Enter | NamedKey::Space) if self.ui_state.focus_visible => {
                self.input.activate = true;
            }
            Key::Named(NamedKey::Escape) => {
                if self.shell.zen {
                    self.apply(Action::Run(Command::ToggleZen), event_loop);
                }
                self.ui_state.focus = None;
                self.ui_state.focus_visible = false;
            }
            // Oxide's own pages scroll with the keyboard too.
            Key::Named(k) if !ctrl && !alt && self.shell.browser.active_tab().is_some_and(oxide_core::Tab::is_internal) => {
                let page = self.gfx.logical_size().1 - 2.0 * Sizes::DEFAULT.titlebar;
                let by = match k {
                    NamedKey::ArrowDown => 48.0,
                    NamedKey::ArrowUp => -48.0,
                    NamedKey::PageDown => page,
                    NamedKey::PageUp => -page,
                    NamedKey::Home => f32::NEG_INFINITY,
                    NamedKey::End => f32::INFINITY,
                    _ => return,
                };
                if let Some(tab) = self.shell.browser.active_tab().map(|t| t.id) {
                    // (The next frame keeps it on the page.)
                    let at = self.shell.page_scroll.entry(tab).or_insert(0.0);
                    *at = (*at + by).clamp(0.0, 1e7);
                }
            }
            _ => {}
        }
    }

    /// Gives a key to what is open of [`crate::arrange`], which then gets all of them: no page
    /// hears any. Returns whether something is.
    fn arrange_key(
        &mut self,
        logical_key: &Key,
        text: Option<&str>,
        mods: ModifiersState,
        shift: bool,
        char_key: &str,
        event_loop: &ActiveEventLoop,
    ) -> bool {
        use crate::arrange::{Do, Part};
        if !self.shell.arrange.is_open() {
            return false;
        }
        let Key::Named(key) = logical_key else {
            if self.shell.arrange.naming.is_some()
                && let Some(k) = self.edit_key(logical_key, text, mods, char_key)
            {
                self.input.keys.push(k);
            }
            return true;
        };
        if self.shell.arrange.drag.is_some_and(|d| d.moving) {
            if *key == NamedKey::Escape {
                self.shell.arrange.drag = None;
            }
            return true;
        }
        if let Some(mut menu) = self.shell.arrange.menu.clone() {
            let rows = menu.rows(&self.shell);
            let act = menu.hover.and_then(|h| rows.get(h)).map(|r| r.act);
            let back = (menu.part != Part::Main).then_some(Do::Part(Part::Main));
            let act = match key {
                NamedKey::ArrowDown | NamedKey::ArrowUp => {
                    menu.step(if *key == NamedKey::ArrowDown { 1 } else { -1 }, rows.len());
                    self.shell.arrange.menu = Some(menu);
                    return true;
                }
                NamedKey::Enter | NamedKey::Space => act,
                NamedKey::ArrowRight => act.filter(|a| matches!(a, Do::Part(p) if *p != Part::Main)),
                NamedKey::ArrowLeft => back,
                NamedKey::Shift | NamedKey::Control | NamedKey::Alt => return true,
                _ => {
                    self.shell.arrange.menu = back.and(self.shell.arrange.menu.take());
                    back
                }
            };
            if let Some(act) = act {
                self.apply(Action::Arrange(act), event_loop);
            }
            return true;
        }
        if self.shell.arrange.naming.is_some()
            && self.ui_state.editing.is_some()
            && let Some(k) = self.edit_key(logical_key, text, mods, char_key)
        {
            self.input.keys.push(k);
            return true;
        }
        match key {
            NamedKey::Tab => self.ui_state.cycle_focus(shift),
            NamedKey::Enter | NamedKey::Space if self.ui_state.focus_visible => self.input.activate = true,
            NamedKey::Escape => {
                crate::arrange::cancel(&mut self.shell);
                (self.ui_state.focus, self.ui_state.focus_visible) = (None, false);
            }
            _ => {}
        }
        true
    }

    /// What a key does in a text field of the window; `None`: nothing there.
    fn edit_key(&self, logical_key: &Key, text: Option<&str>, mods: ModifiersState, char_key: &str) -> Option<EditKey> {
        use NamedKey as N;
        let (ctrl, alt, select) = (mods.control_key() || mods.super_key(), mods.alt_key(), mods.shift_key());
        // (Ctrl with Alt is AltGr on many layouts, which types.)
        if let Some(t) = text.filter(|_| types(text) && ctrl == alt) {
            return Some(EditKey::Insert(t.to_string()));
        }
        if alt {
            return None;
        }
        Some(match logical_key {
            Key::Named(N::Backspace) => EditKey::Backspace { word: ctrl },
            Key::Named(N::Delete) if !(ctrl && select) => EditKey::Delete { word: ctrl },
            Key::Named(N::ArrowLeft) => EditKey::Left { word: ctrl, select },
            Key::Named(N::ArrowRight) => EditKey::Right { word: ctrl, select },
            Key::Named(N::ArrowUp) => EditKey::Up { select },
            Key::Named(N::ArrowDown) => EditKey::Down { select },
            Key::Named(N::Home) => EditKey::Home { all: ctrl, select },
            Key::Named(N::End) => EditKey::End { all: ctrl, select },
            Key::Named(N::PageUp) => EditKey::PageUp,
            Key::Named(N::PageDown) => EditKey::PageDown,
            Key::Named(N::Enter) => EditKey::Enter { ctrl },
            Key::Named(N::Escape) => EditKey::Escape,
            _ if ctrl && !select => match char_key {
                "a" => EditKey::SelectAll,
                "c" => EditKey::Copy,
                "x" => EditKey::Cut,
                "z" => EditKey::Undo,
                "v" => EditKey::Insert(clipboard_text().filter(|t| t.len() <= 1 << 20)?),
                _ => return None,
            },
            _ => return None,
        })
    }
}

/// Whether a key goes somewhere, and does nothing else.
fn is_way(k: &EditKey) -> bool {
    use EditKey as K;
    matches!(k, K::Left { .. } | K::Right { .. } | K::Up { .. } | K::Down { .. } | K::Home { .. } | K::End { .. } | K::PageUp | K::PageDown)
}

/// The clipboard of a window nobody sees: the real one is the user's, who is working.
static UNSEEN: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

fn is_unseen() -> bool {
    std::env::var_os("OXIDE_CAPTURE").is_some()
}

/// Puts text on the system clipboard (logging, not failing, when it's unavailable).
fn set_clipboard(text: &str) {
    if is_unseen() {
        *UNSEEN.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(text.into());
        return;
    }
    match arboard::Clipboard::new().and_then(|mut c| c.set_text(text.to_string())) {
        Ok(()) => tracing::debug!(chars = text.chars().count(), "copied to the clipboard"),
        Err(e) => tracing::warn!(error = %e, "couldn't write the clipboard"),
    }
}

/// The same for a password: it stays out of the system's history of the clipboard, and isn't
/// sent to the user's other devices.
fn set_clipboard_secret(text: &str) {
    if is_unseen() {
        return set_clipboard(text);
    }
    let put = arboard::Clipboard::new().and_then(|mut c| {
        let set = c.set();
        #[cfg(windows)]
        let set = {
            use arboard::SetExtWindows;
            set.exclude_from_history().exclude_from_cloud().exclude_from_monitoring()
        };
        set.text(text.to_string())
    });
    if let Err(e) = put {
        tracing::warn!(error = %e, "couldn't write the clipboard");
    }
}

fn clear_clipboard() {
    if is_unseen() {
        *UNSEEN.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = None;
    } else if let Err(e) = arboard::Clipboard::new().and_then(|mut c| c.clear()) {
        tracing::warn!(error = %e, "couldn't clear the clipboard");
    }
}

/// The system clipboard's text, if any.
fn clipboard_text() -> Option<String> {
    if is_unseen() {
        return UNSEEN.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
    }
    arboard::Clipboard::new().and_then(|mut c| c.get_text()).map_err(|e| tracing::debug!(error = %e, "no clipboard text")).ok()
}
