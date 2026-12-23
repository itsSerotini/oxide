//! Window, event loop and frame scheduling.
//!
//! Frames are rendered on demand: input, an in-flight animation, a page load or the
//! palette caret schedule the next one; an idle browser draws nothing.

use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::Result;
use oxide_core::Browser;
use oxide_core::TabId;
use oxide_core::loader::Loader;
use oxide_core::profile::Profile;
use oxide_gfx::{Gfx, Point, Scene};
use winit::application::ApplicationHandler;
use winit::dpi::{LogicalSize, PhysicalPosition};
use winit::event::{ElementState, KeyEvent, MouseButton, MouseScrollDelta, StartCause, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy};
use winit::keyboard::{Key, KeyCode, ModifiersState, NamedKey, PhysicalKey};
use winit::window::{CursorIcon, Fullscreen, ResizeDirection, Window, WindowId};

use crate::capture::Capture;
use crate::chrome;
use crate::commands::Command;
use crate::palette::Target;
use crate::shell::{Action, PageEvent, Shell, WindowAction};
use crate::tokens::{Sizes, ThemeMode};
use crate::ui::{CursorKind, Input, Ui, UiOutcome, UiState};

/// Opens the browser window and runs until it closes.
pub fn run() -> Result<()> {
    run_with(Vec::new())
}

/// Like [`run`], opening each of `urls` (omnibox input is accepted) in a new tab.
pub fn run_with(urls: Vec<String>) -> Result<()> {
    run_with_options(urls, false)
}

/// Like [`run_with`]; `devtools` opens DevTools at startup (`oxide --devtools`).
pub fn run_with_options(urls: Vec<String>, devtools: bool) -> Result<()> {
    let event_loop = EventLoop::<Wake>::with_user_event().build()?;
    let mut app = App { win: None, error: None, proxy: event_loop.create_proxy(), startup_urls: urls, startup_devtools: devtools };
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
    startup_urls: Vec<String>,
    startup_devtools: bool,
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
    last_drag_click: Option<Instant>,
    next_blink: Option<Instant>,
    loader: Loader,
    /// Last element reported under the pointer, per tab (for `:hover` and mouseover).
    page_hover: Option<(TabId, Option<oxide_html::NodeId>)>,
    /// The page that receives keystrokes: the last one clicked, until the chrome is used.
    page_focus: Option<TabId>,
    /// The page the user last asked to copy or cut in, and when: a page's clipboard
    /// write is only honoured right after one.
    copy_request: Option<(TabId, Instant)>,
    /// When the user last pressed a mouse button or key in a page: pages may only go
    /// fullscreen right after.
    page_input_at: Option<(TabId, Instant)>,
    /// When and where the user last pressed the secondary button in a page: it may have a
    /// menu right after.
    page_menu_at: Option<(TabId, Instant, Point)>,
    /// Which of the user's clicks led to a file already.
    clicks: crate::downloads::Clicks,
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
    ime: Option<(TabId, oxide_gfx::Rect)>,
    /// Where history, bookmarks and the session are saved (`None`: memory only).
    profile: Option<Profile>,
    last_save: Instant,
    capture: Option<Capture>,
    capture_frame_at: Option<Instant>,
    /// The viewport size last sent to each tab's broker, and the latest one shown.
    viewports: std::collections::HashMap<oxide_core::TabId, (u64, f32, f32)>,
    last_viewport: Option<(f32, f32)>,
    /// The layout and scroll position last sent to each tab's page.
    geometry_sent: std::collections::HashMap<oxide_core::TabId, (u64, usize)>,
    scroll_sent: std::collections::HashMap<oxide_core::TabId, (u64, i64, i64)>,
}

fn theme_from(t: Option<winit::window::Theme>) -> ThemeMode {
    match t {
        Some(winit::window::Theme::Light) => ThemeMode::Light,
        _ => ThemeMode::Dark,
    }
}

impl App {
    fn create_window(&mut self, event_loop: &ActiveEventLoop) -> Result<()> {
        #[allow(unused_mut)]
        let mut attrs = Window::default_attributes()
            .with_title("Oxide")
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
        if capture.is_some() {
            attrs = Capture::place(attrs);
        }
        let window = Arc::new(event_loop.create_window(attrs)?);
        let gfx = pollster::block_on(Gfx::new(window.clone()))?;
        // The profile restores the last session, history and bookmarks; without one
        // (no writable folder) everything lives in memory for this run.
        let mut profile = Profile::default_dir().and_then(|dir| match Profile::open(&dir) {
            Ok(p) => {
                tracing::info!(dir = %dir.display(), "profile opened");
                Some(p)
            }
            Err(e) => {
                tracing::warn!(dir = %dir.display(), error = %e, "profile unavailable; nothing will be saved");
                None
            }
        });
        let browser = profile.as_mut().map_or_else(Browser::with_demo_session, Profile::load_browser);
        let mut shell = Shell::with_browser(theme_from(window.theme()), browser);
        shell.maximized = window.is_maximized();
        shell.devtools.open = self.startup_devtools;
        for u in self.startup_urls.drain(..) {
            shell.browser.open_tab(&oxide_core::resolve_input(&u));
        }
        let proxy = std::sync::Mutex::new(self.proxy.clone());
        let mut loader = Loader::with_profile(
            shell.browser.https_mode,
            Arc::new(move || {
                if let Ok(p) = proxy.lock() {
                    let _ = p.send_event(Wake);
                }
            }),
            profile.as_ref().map(|p| p.dir()),
        )?;
        if let Some(p) = &profile {
            loader.downloads().restore(p.downloads().unwrap_or_default());
            shell.downloads.items = loader.downloads().items();
            let filters = loader.start_filters(p.dir().join("Filters"), |f| {
                f.set_on(p.setting("blocker.on").as_deref() != Some("0"));
                f.set_off_sites(p.setting("blocker.off-sites").unwrap_or_default().lines().map(str::to_string));
            });
            shell.shield.filters = Some(filters);
        }
        shell.update.updates = Some(loader.start_updates());
        loader.set_renderer(oxide_core::script::RendererMode::default_for_app());
        // Page layout runs on its own thread; it wakes the event loop when one is ready.
        let layout_proxy = std::sync::Mutex::new(self.proxy.clone());
        shell.layout_worker = Some(crate::webview::LayoutWorker::spawn(Arc::new(move || {
            if let Ok(p) = layout_proxy.lock() {
                let _ = p.send_event(Wake);
            }
        })));
        window.request_redraw();
        self.win = Some(WindowState {
            gfx,
            window,
            shell,
            scene: Scene::default(),
            ui_state: UiState::default(),
            input: Input::default(),
            modifiers: ModifiersState::empty(),
            outcome: UiOutcome { redraw: false, animating: false, cursor: CursorKind::Default, in_drag_region: false },
            edge: None,
            cursor: CursorIcon::Default,
            shown: false,
            last_drag_click: None,
            page_hover: None,
            page_focus: None,
            copy_request: None,
            page_input_at: None,
            version: None,
            page_menu_at: None,
            clicks: Default::default(),
            downloads_saved: 0,
            page_fullscreen: None,
            page_pointer: None,
            ime: None,
            profile,
            capture,
            capture_frame_at: None,
            viewports: Default::default(),
            last_viewport: None,
            geometry_sent: Default::default(),
            scroll_sent: Default::default(),
            last_save: Instant::now(),
            next_blink: None,
            loader,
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
        if w.loader.downloads().take_news() {
            w.shell.downloads.set(w.loader.downloads().items());
            changed = true;
        }
        // News of its lists comes this way.
        changed |= w.shell.shield.open;
        // So does that of a new version.
        let version = w.shell.update.updates.as_ref().map(oxide_core::updates::Updates::state);
        changed |= version != w.version;
        w.version = version;
        for ev in w.loader.drain() {
            use oxide_core::loader::LoadEvent;
            use oxide_core::page::PageError;
            // A load that turned out to be a file: it is saved, and the tab or frame goes on
            // with what it had.
            if let LoadEvent::Done { tab, nav, result } = &ev {
                let led = if oxide_core::frames::is_frame(*tab) { (None, false) } else { w.clicks.arrived(*nav) };
                if let Err(PageError::File(file)) = result {
                    w.save_file(*tab, *nav, file, led);
                } else if !led.1 && w.shell.browser.tab_any(*tab).is_some_and(|t| t.nav == *nav && t.place(t.cursor).asked_by.is_none()) {
                    w.clicks.forgive(*tab);
                }
            }
            // What a page starts is noted with the click it is for, once it has a number.
            let leads = match &ev {
                LoadEvent::Navigate { tab, nav, .. } => Some((*tab, *nav, w.click_in(*tab), false)),
                LoadEvent::History { tab, nav, change } if change.is_go() => Some((*tab, *nav, w.click_in(*tab), true)),
                _ => None,
            };
            // Frames update their own tree; messages between windows are delivered there.
            let browser = &w.shell.browser;
            let page_of = |t: oxide_core::TabId| match browser.tab(t).map(|t| (t.nav, &t.load)) {
                Some((nav, oxide_core::LoadState::Loaded(p))) => Some((nav, p.clone())),
                _ => None,
            };
            let is_frame_event = matches!(&ev, LoadEvent::Done { tab, .. } | LoadEvent::Updated { tab, .. } | LoadEvent::ImagesUpdated { tab, .. } if oxide_core::frames::is_frame(*tab));
            let Some(ev) = w.shell.frames.dispatch(ev, &mut w.loader, &page_of) else {
                changed |= is_frame_event;
                continue;
            };
            // New tabs only as the user acts: no page opens them by itself.
            if let LoadEvent::OpenTab { tab, nav, url, no_downloads } = &ev {
                let gesture = {
                    let frames = &w.shell.frames;
                    w.page_input_at.take_if(|(t, at)| at.elapsed() < Duration::from_secs(5) && frames.within(*t, *tab))
                };
                if let Some((_, at)) = gesture
                    && let Some((_, page)) = w.shell.page_of(*tab).filter(|(n, _)| n == nav)
                {
                    let new = w.shell.browser.open_tab_for(url, Some(page.site()));
                    // The same click: it is good for one file, here or there.
                    if let Some(nav) = w.nav_of(new) {
                        w.clicks.led(nav, Some(at), false);
                    }
                    if *no_downloads || w.may_not_save(*tab) {
                        w.clicks.forbid(new);
                    }
                    changed = true;
                }
                continue;
            }
            if let LoadEvent::Download { tab, nav, url, name } = ev {
                if let Some((_, page)) = w.shell.page_of(tab).filter(|(n, _)| *n == nav && !w.may_not_save(tab)) {
                    let click = w.click_in(tab);
                    let clicked = w.clicks.allows(click);
                    let hint = oxide_core::downloads::Hint { name, origin: page.principal.url().clone() };
                    w.loader.downloads().get(url, Some(hint), &page.asker, oxide_core::frames::is_frame(tab), clicked);
                }
                continue;
            }
            if let LoadEvent::SaveData { tab, nav, name, mime, data } = ev {
                if let Some((_, page)) = w.shell.page_of(tab).filter(|(n, _)| *n == nav && !w.may_not_save(tab)) {
                    let click = w.click_in(tab);
                    let clicked = w.clicks.allows(click);
                    w.loader.downloads().save(data, &name, &mime, &page.site(), &page.url, clicked);
                }
                continue;
            }
            // A menu, right after the user asked for one there.
            if let LoadEvent::Menu { tab, nav, link, image } = ev {
                let frames = &w.shell.frames;
                let asked = |(t, at, _): &mut (TabId, Instant, Point)| at.elapsed() < Duration::from_secs(2) && frames.within(tab, *t);
                if let Some((.., at)) = w.page_menu_at.take_if(asked)
                    && w.shell.page_of(tab).is_some_and(|(n, _)| n == nav)
                {
                    w.shell.page_menu = crate::page_menu::PageMenu::new(tab, nav, link, image, at);
                    changed = true;
                }
                continue;
            }
            if let LoadEvent::OpenSelect { tab, nav, node } = ev {
                let gesture = w.page_input_at.is_some_and(|(t, at)| t == tab && at.elapsed() < Duration::from_secs(5));
                changed |= gesture && w.shell.open_select_for_page(tab, nav, node);
                continue;
            }
            // An element asks for fullscreen: granted to the active tab right after the user
            // interacted with it; otherwise (and for frames) the page hears it was refused.
            if let LoadEvent::Fullscreen { tab, nav, on } = ev {
                let current = w.shell.browser.active_tab().is_some_and(|t| t.id == tab && t.nav == nav);
                // One each time: a page the user made leave fullscreen doesn't go back by itself.
                let frames = &w.shell.frames;
                let acted = |(t, at): &mut (TabId, Instant)| at.elapsed() < Duration::from_secs(5) && frames.within(*t, tab);
                let allowed = on
                    && current
                    && match w.page_fullscreen == Some(tab) {
                        // For another of its elements, unless the user has just left.
                        true => w.shell.zen,
                        false => w.page_input_at.take_if(acted).is_some(),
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
            if let LoadEvent::ScrollTo { tab, nav, y, .. } = ev {
                let current = match w.shell.frames.get(tab) {
                    Some(f) => f.nav == nav,
                    None => w.shell.browser.tab(tab).is_some_and(|t| t.nav == nav),
                };
                if current {
                    w.shell.page_scroll.insert(tab, y);
                    w.shell.coming_back.remove(&tab);
                    w.shell.scroll_jumps.insert(tab);
                    changed = true;
                }
                continue;
            }
            if let LoadEvent::Pointer { tab, nav, ask } = ev {
                if w.shell.page_of(tab).is_some_and(|(n, _)| n == nav) {
                    if ask == oxide_core::script::PointerAsk::PressTaken {
                        w.shell.selections.entry(tab).or_default().clear();
                        changed = true;
                    } else {
                        changed |= w.shell.scrolling.ask(tab, nav, ask);
                    }
                }
                continue;
            }
            // A tab's page arrived or changed: its iframes follow.
            let synced = match &ev {
                LoadEvent::Done { tab, .. } | LoadEvent::Updated { tab, .. } => Some(*tab),
                _ => None,
            };
            let file = if let LoadEvent::Done { tab, result: Err(PageError::File(_)), .. } = &ev { Some(*tab) } else { None };
            changed |= w.shell.browser.apply_load_event(ev);
            if let Some((tab, before, click, back)) = leads
                && let Some(nav) = w.nav_of(tab).filter(|n| *n != before)
            {
                w.clicks.led(nav, click, back);
            }
            if let Some(t) = file.and_then(|t| w.shell.browser.tab_any(t)) {
                let (tab, y) = (t.id, t.place(t.cursor).scroll);
                w.shell.come_back_to(tab, y);
            }
            if let Some(tab) = synced
                && let Some(t) = w.shell.browser.tab(tab)
                && let oxide_core::LoadState::Loaded(page) = &t.load
            {
                let (nav, page) = (t.nav, page.clone());
                w.shell.frames.sync(tab, nav, &page, &mut w.loader);
            }
        }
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
        if let (StartCause::ResumeTimeReached { .. }, Some(w)) = (cause, &self.win) {
            w.window.request_redraw();
        }
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, _id: WindowId, event: WindowEvent) {
        let Some(w) = self.win.as_mut() else { return };
        match event {
            WindowEvent::CloseRequested => w.close(event_loop, false),
            WindowEvent::RedrawRequested => w.frame(event_loop),
            WindowEvent::Resized(size) => {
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
            }
            WindowEvent::CursorMoved { position, .. } => w.on_cursor(position),
            // The real pointer is never in a captured window; only posted moves are.
            WindowEvent::CursorLeft { .. } if w.capture.is_some() => {}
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
            WindowEvent::Focused(_) | WindowEvent::Occluded(false) => w.window.request_redraw(),
            _ => {}
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        // Windows rarely asks a window outside the desktop to paint, so a captured one
        // keeps its own time.
        if let Some(w) = self.win.as_mut().filter(|w| w.capture.is_some()) {
            if w.capture_frame_at.is_none_or(|t| Instant::now() >= t) {
                w.capture_frame_at = Some(Instant::now() + Duration::from_millis(30));
                w.frame(event_loop);
            }
            return event_loop.set_control_flow(w.capture_frame_at.map_or(ControlFlow::Poll, ControlFlow::WaitUntil));
        }
        let flow = match self.win.as_ref().and_then(|w| w.next_blink) {
            Some(t) => ControlFlow::WaitUntil(t),
            None => ControlFlow::Wait,
        };
        event_loop.set_control_flow(flow);
    }
}

impl WindowState {
    fn frame(&mut self, event_loop: &ActiveEventLoop) {
        // The user left zen mode (Esc, F11): the page's fullscreen element is done.
        if !self.shell.zen
            && let Some(tab) = self.page_fullscreen.take()
        {
            self.loader.send(tab, oxide_core::script::HostMsg::FullscreenExited);
            // What the user did before that was for what they left.
            self.page_input_at = None;
        }
        let now = Instant::now();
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
        if self.shell.shield.open {
            let tab = self.shell.browser.active_tab().map(|t| t.id);
            let frames = self.shell.frames.all().map(|f| f.id).filter(|&f| tab.is_some_and(|t| self.shell.frames.within(f, t)));
            let logs = tab.into_iter().chain(frames).filter_map(|t| self.loader.devtools_log(t));
            self.shell.shield.blocked = logs.map(|l| l.lock().blocked).sum();
        }
        let mut actions = Vec::new();
        let outcome = {
            let mut ui = Ui::new(&mut self.scene, &mut self.gfx.text, theme, &self.input, &mut self.ui_state, now);
            chrome::build(&mut ui, &mut self.shell, w, h, &mut actions);
            ui.finish()
        };
        self.shell.perf.build_ms = build_start.elapsed().as_secs_f32() * 1000.0;

        if let Some(c) = &self.capture {
            c.before_frame(&mut self.gfx);
        }
        let stats = self.gfx.render(&self.scene, theme.p().bg_sidebar);
        if let Some(c) = &self.capture {
            c.after_frame(&mut self.gfx);
        }
        if stats.presented {
            self.shell.perf.encode_ms = stats.encode_ms;
            if outcome.animating {
                self.shell.perf.record_present(now);
            }
        }
        if !self.shown {
            // Some swapchains will not present to a hidden window; reveal and paint again.
            self.window.set_visible(true);
            self.shown = true;
            self.window.request_redraw();
        }
        self.input.end_frame();
        self.outcome = outcome;

        // Page pointer reports arrive every frame; they never count as "something
        // happened" for redraw purposes (that would redraw forever).
        let (page_input, actions): (Vec<Action>, Vec<Action>) = actions.into_iter().partition(|a| matches!(a, Action::PageInput { .. }));
        self.route_page_input(page_input, pressed_this_frame);
        let had_actions = !actions.is_empty();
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
        self.persist(false);
        self.update_cursor();
        self.update_ime();

        // Caret blink is the only timer; everything else is event- or animation-driven.
        self.next_blink = self.shell.palette.open.then(|| {
            let half = theme.tokens.motion.caret_blink;
            let since = now.saturating_duration_since(self.shell.palette.opened_at).as_secs_f32();
            let next = ((since / half).floor() + 1.0) * half;
            self.shell.palette.opened_at + Duration::from_secs_f32(next)
        });
        if outcome.redraw || busy || had_actions || !stats.presented {
            self.window.request_redraw();
        }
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
        let frames = &self.shell.frames;
        self.loader.retain(|t| live.contains(&t) || frames.get(t).is_some());
        self.shell.scrolling.retain(|t| live.contains(&t) || frames.get(t).is_some());
        // Frames come and go as long as their page is open.
        let s = &mut self.shell;
        let gone = |t: &TabId| oxide_core::frames::is_frame(*t) && s.frames.get(*t).is_none();
        s.layouts.retain(|t, _| !gone(t));
        s.page_scroll.retain(|t, _| !gone(t));
        s.page_height.retain(|t, _| !gone(t));
        s.frame_rects.retain(|t, _| !gone(t));
        s.selections.retain(|t, _| !gone(t));
        s.views.retain(|t, _| !gone(t));
        s.drawn.retain(|t, _| !gone(t));

        for (tab, entry) in self.shell.browser.take_traversals() {
            self.loader.send(tab, oxide_core::script::HostMsg::Traverse(entry));
        }
        let requests = self.shell.browser.take_load_requests();
        if requests.is_empty() {
            return;
        }
        let (w, h) = self.gfx.logical_size();
        // New loads start at the size pages were last shown at (a guess before the first frame).
        let (width, height) = self.last_viewport.unwrap_or_else(|| {
            ((w - if self.shell.sidebar_open && !self.shell.zen { self.shell.sidebar_width } else { 0.0 }).max(320.0), h)
        });
        let media = oxide_css::media::MediaContext { width, height, ..Default::default() };
        for r in requests {
            self.shell.come_back_to(r.tab, r.scroll);
            self.loader.start_with(r.tab, r.nav, r.url, r.post, r.asked_by, media);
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
        self.loader.downloads().cancel_all();
        self.persist(true);
        event_loop.exit();
    }

    /// The number of a tab's newest load.
    fn nav_of(&self, tab: TabId) -> Option<u64> {
        self.shell.browser.tab_any(tab).map(|t| t.nav)
    }

    /// Whether a page is in a tab that was opened by a frame which may not save files.
    fn may_not_save(&self, tab: TabId) -> bool {
        self.clicks.is_forbidden(self.shell.frames.root_of(tab))
    }

    /// When the user last did something in a page, or in one of the pages around it.
    fn click_in(&self, tab: TabId) -> Option<Instant> {
        self.page_input_at
            .filter(|(t, at)| {
                at.elapsed() < crate::downloads::Clicks::FRESH && (self.shell.frames.within(tab, *t) || self.shell.frames.within(*t, tab))
            })
            .map(|(_, at)| at)
    }

    /// Saves what a tab or frame loaded, a file. `led`: the click that led there.
    fn save_file(&mut self, tab: TabId, nav: u64, file: &oxide_core::downloads::Handoff, (led, back): (Option<Instant>, bool)) {
        let (by, click) = match self.shell.frames.get(tab) {
            Some(f) if f.nav == nav && f.may_download() && !self.may_not_save(tab) => (Some(f.around.site.clone()), self.click_in(tab)),
            Some(_) => {
                // Its connection must not wait for the frame to go.
                file.refuse();
                return;
            }
            None => match self.shell.browser.tab_any(tab).filter(|t| t.nav == nav) {
                Some(t) => {
                    let by = t.place(t.cursor).asked_by;
                    // The user may have chosen this place once, but it was a page that came back to it.
                    let by = by.or_else(|| {
                        back.then(|| oxide_net::Url::parse(t.url()).map_or(String::new(), |u| oxide_net::cookies::site_of(&u)))
                    });
                    if by.is_some() && self.may_not_save(tab) {
                        file.refuse();
                        return;
                    }
                    (by, led)
                }
                None => return,
            },
        };
        let clicked = by.is_none() || self.clicks.allows(click);
        self.loader.downloads().offer(file, by.as_deref(), clicked);
    }

    fn download_action(&mut self, a: crate::downloads::DownloadAction, event_loop: &ActiveEventLoop) {
        use crate::downloads::DownloadAction as D;
        let list = self.loader.downloads().clone();
        let panel = &mut self.shell.downloads;
        match a {
            D::Allow(id) => list.allow(id),
            D::Cancel(id) => list.cancel(id),
            D::Retry(id) => list.retry(id),
            D::Forget(id) => list.forget(id),
            D::ForgetAll => list.forget_since(None),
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
        self.shell.downloads.set(list.items());
        self.window.request_redraw();
    }

    fn update_action(&mut self, a: crate::updates::UpdateAction, event_loop: &ActiveEventLoop) {
        let Some(updates) = self.shell.update.updates.clone() else { return };
        let bar = &mut self.shell.update;
        bar.asked = false;
        // What closes a message says nothing about the new version.
        let told = bar.problem.take().is_some();
        if a == crate::updates::UpdateAction::Later {
            if !told {
                bar.later = Some(updates.state());
            }
            return;
        }
        if self.loader.downloads().active() > 0 {
            bar.problem = Some("Files are still downloading.".into());
            self.shell.downloads.open = true;
            return;
        }
        match updates.install() {
            Ok(()) => self.close(event_loop, true),
            Err(e) => {
                tracing::warn!(error = %e, "the new version can't be started");
                bar.problem = Some(e);
            }
        }
    }

    fn shield_action(&mut self, a: crate::shield::ShieldAction, event_loop: &ActiveEventLoop) {
        use crate::shield::ShieldAction as S;
        let Some(filters) = self.shell.shield.filters.clone() else { return };
        match a {
            S::Update => return filters.update_now(),
            S::All(on) => filters.set_on(on),
            S::Site(on) => {
                if let Some(u) = self.shell.browser.active_tab().and_then(|t| oxide_net::Url::parse(t.url()).ok()) {
                    filters.set_on_for(&u, on);
                }
            }
        }
        if let Some(p) = &self.profile {
            let saved = p
                .set_setting("blocker.on", if filters.is_on() { "1" } else { "0" })
                .and_then(|()| p.set_setting("blocker.off-sites", &filters.off_sites().join("\n")));
            if let Err(e) = saved {
                tracing::warn!(error = %e, "couldn't save the ad blocker's settings");
            }
        }
        // The page shows it at once.
        self.apply(Action::Run(Command::Reload), event_loop);
    }

    fn menu_action(&mut self, tab: TabId, act: crate::page_menu::MenuAction) {
        use crate::page_menu::MenuAction as M;
        self.shell.page_menu = None;
        let Some((_, page)) = self.shell.page_of(tab) else { return };
        match act {
            M::OpenInTab(url) => {
                let new = self.shell.browser.open_tab_for(url.as_str(), Some(page.site()));
                if let Some(nav) = self.nav_of(new) {
                    self.clicks.led(nav, Some(Instant::now()), false);
                }
            }
            M::Save(url) => {
                self.loader.downloads().get(url, None, &page.asker, oxide_core::frames::is_frame(tab), true);
            }
            M::Copy(url) => set_clipboard(url.as_str()),
        }
    }

    /// Carries out the "Clear browsing data" sheet's choice.
    fn clear_browsing_data(&mut self, choice: crate::clear_data::ClearData) {
        let since = choice.range.since(std::time::SystemTime::now());
        if choice.history {
            self.loader.downloads().forget_since(since);
            self.shell.downloads.set(self.loader.downloads().items());
            match self.profile.as_mut() {
                Some(profile) => {
                    // Record pending visits first, so the range covers them too.
                    let mut changes = self.shell.browser.take_profile_changes();
                    changes.push(oxide_core::ProfileChange::ClearHistory { since });
                    if let Err(e) = profile.apply(&changes) {
                        tracing::warn!(error = %e, "couldn't clear history");
                    }
                    self.shell.browser.history = profile.history().unwrap_or_default();
                }
                // Without a profile there are no visit times: clear it all.
                None => self.shell.browser.clear_history(),
            }
        }
        let net = self.loader.net();
        if choice.cache {
            match since {
                Some(t) => net.clear_cache_since(t),
                None => net.clear_cache(),
            }
        }
        if choice.cookies {
            net.clear_cookies();
            self.loader.clear_site_data();
        }
        self.shell.palette.invalidate();
        tracing::info!(?choice, "browsing data cleared");
    }

    /// Records history/bookmark changes right away, and saves the open session at most
    /// every 2 seconds (`force`: now, e.g. on exit). Unchanged sessions aren't rewritten.
    fn persist(&mut self, force: bool) {
        let Some(profile) = self.profile.as_mut() else { return };
        let changes = self.shell.browser.take_profile_changes();
        if let Err(e) = profile.apply(&changes) {
            tracing::warn!(error = %e, "couldn't save history or bookmarks");
        }
        if let Some(items) = self.loader.downloads().changed_since(&mut self.downloads_saved)
            && let Err(e) = profile.save_downloads(&items)
        {
            tracing::warn!(error = %e, "couldn't save the list of downloads");
        }
        if force || self.last_save.elapsed() >= Duration::from_secs(2) {
            self.last_save = Instant::now();
            if let Err(e) = profile.save_session(&self.shell.browser.session()) {
                tracing::warn!(error = %e, "couldn't save the session");
            }
        }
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
                    self.page_input_at = Some((tab, Instant::now()));
                    if button == 2 {
                        self.page_menu_at = self.input.mouse.map(|m| (tab, Instant::now(), m));
                    }
                    self.loader.send(tab, HostMsg::PointerDown(n, button));
                }
                PageEvent::Up(n, button) => {
                    self.loader.send(tab, HostMsg::PointerUp(n, button));
                }
                PageEvent::Caret(node, caret, extend) => {
                    self.loader.send(tab, HostMsg::Caret { node, caret, extend });
                }
            }
        }
        if pressed {
            self.page_focus = pressed_page;
            if pressed_page.is_some() {
                // Typing now goes to the page, not to a chrome control.
                self.ui_state.focus = None;
                self.ui_state.focus_visible = false;
            }
        }
    }

    /// Forwards a key to the focused page, if any. Returns whether it was sent.
    /// The page keys go to: the one clicked last, else the active tab (a page has the
    /// keyboard after it loads, until the user clicks the chrome).
    fn key_target(&self) -> Option<TabId> {
        self.page_focus.or_else(|| self.shell.browser.active_tab().map(|t| t.id))
    }

    fn page_key(&mut self, event: &KeyEvent, down: bool) -> bool {
        let Some(tab) = self.key_target() else { return false };
        if self.shell.palette.open || self.ui_state.focus.is_some() {
            return false;
        }
        // Escape is for leaving things: it lets a page open nothing.
        // Nor does a key that is held say it again and again.
        if down && !event.repeat && !matches!(event.logical_key, Key::Named(NamedKey::Escape)) {
            self.page_input_at = Some((tab, Instant::now()));
        }
        let key = oxide_core::script::KeyInput {
            key: match (&event.logical_key, event.text.as_deref()) {
                (Key::Character(s), _) => s.to_string(),
                (Key::Named(NamedKey::Space), _) => " ".into(),
                (Key::Named(n), _) => format!("{n:?}"),
                // Injected or composed input (IME, on-screen keyboards) may carry text
                // without an identified key: the text is the best `key` there is.
                (_, Some(t)) if !t.is_empty() && !t.chars().any(char::is_control) => t.to_string(),
                _ => "Unidentified".into(),
            },
            code: match event.physical_key {
                PhysicalKey::Code(c) => format!("{c:?}"),
                PhysicalKey::Unidentified(_) => String::new(),
            },
            text: event.text.as_ref().map(|t| t.to_string()),
            mods: oxide_core::script::Modifiers {
                shift: self.modifiers.shift_key(),
                ctrl: self.modifiers.control_key(),
                alt: self.modifiers.alt_key(),
                meta: self.modifiers.super_key(),
            },
            repeat: event.repeat,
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
        self.shell.selections.get(&tab)?.text(list)
    }

    fn apply(&mut self, action: Action, event_loop: &ActiveEventLoop) {
        // Page clicks need the loader (script threads), which the shell doesn't own.
        let action = match action {
            Action::PageGeometry { tab, nav, list: crate::shell::LayoutRef(list) } => {
                // Once per layout: each element's border box (the union of its regions).
                let key = (nav, std::sync::Arc::as_ptr(&list) as usize);
                if self.geometry_sent.insert(tab, key) != Some(key) {
                    let msg = oxide_core::script::HostMsg::Layout {
                        revision: list.revision,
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
                if self.viewports.insert(tab, (nav, width, height)) != Some((nav, width, height)) {
                    let media = oxide_css::media::MediaContext { width, height, ..Default::default() };
                    self.loader.set_viewport(tab, media);
                }
                self.last_viewport = Some((width, height));
                return;
            }
            Action::Download(a) => return self.download_action(a, event_loop),
            Action::Shield(a) => return self.shield_action(a, event_loop),
            Action::Update(a) => return self.update_action(a, event_loop),
            Action::PageMenu { tab, act } => return self.menu_action(tab, act),
            Action::ClearData(choice) => {
                self.clear_browsing_data(choice);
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
            Action::SelectOption { tab, node, index } => {
                self.loader.send(tab, oxide_core::script::HostMsg::SelectOption { node, index });
                self.shell.select = None;
                return;
            }
            Action::PageClick { tab, node, link, new_tab } => {
                // A click on a `<select>` opens its popup (the page still gets the click).
                if let Some(n) = node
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
            Action::Navigate { tab, url, new_tab: false } if oxide_core::frames::is_frame(tab) => {
                if let Ok(u) = oxide_net::Url::parse(&url) {
                    self.shell.frames.navigate(tab, u, &mut self.loader);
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
        if let Some((tab, new_tab)) = followed {
            let tab = if new_tab { self.shell.browser.workspace().active.unwrap_or(tab) } else { tab };
            if let Some(nav) = self.nav_of(tab) {
                self.clicks.led(nav, Some(Instant::now()), false);
            }
        }
    }

    fn window_action(&mut self, wa: WindowAction, event_loop: &ActiveEventLoop) {
        match wa {
            WindowAction::Minimize => self.window.set_minimized(true),
            WindowAction::ToggleMaximize => self.window.set_maximized(!self.window.is_maximized()),
            WindowAction::Close => self.close(event_loop, false),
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
        let target = self.key_target().filter(|_| !self.shell.palette.open && self.ui_state.focus.is_none()).and_then(|tab| {
            let (_, page) = self.shell.page_of(tab)?;
            let f = page
                .form
                .focus
                .filter(|&f| oxide_html::form::is_text_field(&page.document, f) && !oxide_html::form::is_password(&page.document, f))?;
            let (frame, scroll) = *self.shell.views.get(&tab)?;
            let field = self.shell.layouts.get(&tab)?.list.field(f).cloned()?;
            let caret = page.form.caret + page.form.preedit.as_ref().map_or(0, |p| p.chars().count());
            let r = field.caret_rect(caret).unwrap_or(field.rect);
            let (dx, dy) = self.shell.with_scrolled(tab, |list, s| list.geometry.shift(field.space, s))?;
            Some((tab, oxide_gfx::Rect::new(frame.x + r.x + dx, frame.y + r.y + dy - scroll, 1.0, r.h)))
        });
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

    /// Input method events go to the page that has the keyboard: the composition shows
    /// in its field, and committed text is inserted.
    fn on_ime(&mut self, ime: winit::event::Ime) {
        use oxide_core::script::HostMsg;
        let Some((tab, _)) = self.ime else { return };
        match ime {
            winit::event::Ime::Preedit(text, _) => {
                self.loader.send(tab, HostMsg::Composition((!text.is_empty()).then_some(text)));
            }
            winit::event::Ime::Commit(text) => {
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
            MouseButton::Back if pressed => return self.apply(Action::Run(Command::Back), event_loop),
            MouseButton::Forward if pressed => return self.apply(Action::Run(Command::Forward), event_loop),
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
            if self.outcome.in_drag_region && !self.shell.palette.open {
                let now = Instant::now();
                let double = self.last_drag_click.is_some_and(|t| now - t < Duration::from_millis(400));
                self.last_drag_click = Some(now);
                if double {
                    self.window_action(WindowAction::ToggleMaximize, event_loop);
                } else {
                    let _ = self.window.drag_window();
                }
                return;
            }
            self.input.down = true;
            self.input.pressed = true;
        } else {
            self.input.down = false;
            self.input.released = true;
        }
        self.window.request_redraw();
    }

    fn on_key(&mut self, event: &KeyEvent, event_loop: &ActiveEventLoop) {
        let ctrl = self.modifiers.control_key() || self.modifiers.super_key();
        let alt = self.modifiers.alt_key();
        let shift = self.modifiers.shift_key();
        let char_key = match &event.logical_key {
            Key::Character(s) => s.to_lowercase(),
            _ => String::new(),
        };
        let physical = match event.physical_key {
            PhysicalKey::Code(c) => Some(c),
            PhysicalKey::Unidentified(_) => None,
        };
        self.window.request_redraw();

        if self.shell.palette.open {
            let rows = chrome::palette_visible_rows(self.gfx.logical_size().1, &self.shell.theme().tokens);
            let pal = &mut self.shell.palette;
            pal.opened_at = Instant::now(); // keep the caret solid while typing
            match &event.logical_key {
                Key::Named(NamedKey::Escape) => pal.hide(),
                Key::Named(NamedKey::Enter) => {
                    if let Some(a) = pal.selected_action() {
                        self.apply(Action::Palette(a), event_loop);
                    }
                }
                Key::Named(NamedKey::ArrowDown) => pal.move_selection(1, rows),
                Key::Named(NamedKey::ArrowUp) => pal.move_selection(-1, rows),
                Key::Named(NamedKey::Tab) => pal.move_selection(if shift { -1 } else { 1 }, rows),
                Key::Named(NamedKey::Backspace) => pal.backspace(ctrl),
                _ if ctrl && char_key == "a" => pal.select_all(),
                _ if ctrl && (char_key == "k" || char_key == "l") => pal.hide(),
                _ if !ctrl && !alt || (ctrl && alt) => {
                    // Ctrl+Alt is AltGr on many layouts; let its characters through.
                    if let Some(text) = &event.text {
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
            match &event.logical_key {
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

        if let Some(menu) = self.shell.page_menu.as_mut() {
            match &event.logical_key {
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

        if self.shell.shield.open && event.logical_key == Key::Named(NamedKey::Escape) {
            self.shell.shield.open = false;
            return;
        }

        // The clear-data sheet is modal: Esc closes it, and keys never reach the page.
        if self.shell.clear_data.open {
            match &event.logical_key {
                Key::Named(NamedKey::Escape) => self.shell.clear_data.open = false,
                Key::Named(NamedKey::Tab) => self.ui_state.cycle_focus(shift),
                Key::Named(NamedKey::Enter | NamedKey::Space) if self.ui_state.focus_visible => self.input.activate = true,
                _ => {}
            }
            return;
        }

        // Typing into the DevTools console.
        if self.shell.devtools.input_focused {
            let dt = &mut self.shell.devtools;
            match &event.logical_key {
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
                    if let Some(text) = &event.text {
                        dt.input.extend(text.chars().filter(|c| !c.is_control()));
                    }
                }
                _ => {}
            }
            return;
        }
        if self.shell.devtools.picking && matches!(event.logical_key, Key::Named(NamedKey::Escape)) {
            self.shell.devtools.picking = false;
            return;
        }

        let cmd = match (&event.logical_key, physical) {
            (Key::Named(NamedKey::F12), _) => Some(Command::ToggleDevTools),
            (_, Some(KeyCode::KeyI)) if ctrl && shift && !alt => Some(Command::ToggleDevTools),
            (_, Some(KeyCode::KeyC)) if ctrl && shift && !alt => Some(Command::PickElement),
            (Key::Named(NamedKey::Delete), _) if ctrl && shift => Some(Command::ClearBrowsingData),
            (Key::Named(NamedKey::F11), _) => Some(Command::ToggleZen),
            (_, Some(KeyCode::KeyS)) if ctrl && alt => Some(Command::ToggleZen),
            (Key::Named(NamedKey::F5), _) => Some(Command::Reload),
            (Key::Named(NamedKey::Tab), _) if ctrl => Some(if shift { Command::PrevTab } else { Command::NextTab }),
            (Key::Named(NamedKey::ArrowLeft), _) if alt => Some(Command::Back),
            (Key::Named(NamedKey::ArrowRight), _) if alt => Some(Command::Forward),
            (_, Some(KeyCode::Backslash)) if ctrl => Some(Command::ToggleSplit),
            (_, Some(code @ (KeyCode::Digit1 | KeyCode::Digit2 | KeyCode::Digit3))) if alt && !ctrl => {
                Some(Command::SwitchWorkspace(match code {
                    KeyCode::Digit1 => 0,
                    KeyCode::Digit2 => 1,
                    _ => 2,
                }))
            }
            _ if ctrl && !alt => match char_key.as_str() {
                "k" => {
                    self.apply(Action::OpenPalette(None, Target::NewTab), event_loop);
                    return;
                }
                "j" => Some(Command::Downloads),
                "l" => Some(Command::OpenAddress),
                "t" => Some(Command::NewTab),
                "w" => Some(Command::CloseTab),
                "r" => Some(Command::Reload),
                "b" => Some(Command::ToggleSidebar),
                _ => None,
            },
            _ => None,
        };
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
            && self.page_key(event, true)
        {
            if let Some(text) = clipboard_text().filter(|t| !t.is_empty() && t.len() <= 16 << 20) {
                self.loader.send(tab, oxide_core::script::HostMsg::Paste(text));
            }
            return;
        }
        // A page that was clicked last gets the keys browser shortcuts didn't take.
        if self.page_key(event, true) {
            if matches!(event.logical_key, Key::Named(NamedKey::Escape)) && self.shell.zen {
                self.apply(Action::Run(Command::ToggleZen), event_loop);
            }
            return;
        }

        // Keyboard focus traversal for the chrome.
        match &event.logical_key {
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
            _ => {}
        }
    }
}

/// Puts text on the system clipboard (logging, not failing, when it's unavailable).
fn set_clipboard(text: &str) {
    match arboard::Clipboard::new().and_then(|mut c| c.set_text(text.to_string())) {
        Ok(()) => tracing::debug!(chars = text.chars().count(), "copied to the clipboard"),
        Err(e) => tracing::warn!(error = %e, "couldn't write the clipboard"),
    }
}

/// The system clipboard's text, if any.
fn clipboard_text() -> Option<String> {
    arboard::Clipboard::new().and_then(|mut c| c.get_text()).map_err(|e| tracing::debug!(error = %e, "no clipboard text")).ok()
}
