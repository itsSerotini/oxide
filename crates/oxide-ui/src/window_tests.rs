//! The window's frames, drawn without a GPU: what a page's input does, and in which
//! order things are painted.

use std::sync::Arc;
use std::time::Instant;

use oxide_core::loader::LoadEvent;
use oxide_core::script::PointerAsk;
use oxide_core::{Browser, TabId};
use oxide_gfx::{Point, Rect, Scene, TextSystem};
use oxide_html::NodeId;

use crate::shell::{Action, PageEvent, Shell};
use crate::tokens::ThemeMode;
use crate::ui::{EditKey, Input, Ui, UiState};

struct Window {
    shell: Shell,
    scene: Scene,
    text: TextSystem,
    input: Input,
    state: UiState,
    tab: TabId,
    /// Whether the last frame had something moving, and when something will.
    animates: bool,
    wake: Option<Instant>,
    /// Whether the last frame did something that takes another one.
    acted: bool,
}

impl Window {
    fn new(html: &str) -> Self {
        let mut shell = Shell::with_browser(ThemeMode::Dark, Browser::with_demo_session());
        // (Not what this computer is set to: Windows Server has animations off.)
        shell.reduced_motion = false;
        shell.settings.set("layout.side-open", "0");
        let tab = Self::add(&mut shell, html);
        let (scene, text) = (Scene::default(), TextSystem::new());
        let mut w =
            Self { shell, scene, text, input: Input::default(), state: UiState::default(), tab, animates: false, wake: None, acted: false };
        w.frame();
        w.frame();
        w
    }

    /// Opens a page in a tab of its own.
    fn add(shell: &mut Shell, html: &str) -> TabId {
        let url = oxide_net::Url::parse(&format!("data:text/html,<style>body{{margin:0}}</style>{html}")).unwrap();
        let tab = shell.browser.open_tab(url.as_str());
        shell.browser.activate(tab);
        let nav = shell.browser.tab(tab).unwrap().nav;
        let page = Arc::new(oxide_core::page::load_blocking(url, oxide_css::media::MediaContext::default()).unwrap());
        shell.browser.apply_load_event(LoadEvent::Done { tab, nav, result: Ok(page) });
        tab
    }

    /// Draws a frame and returns what the page heard.
    fn frame(&mut self) -> Vec<PageEvent> {
        let mut actions = Vec::new();
        let theme = self.shell.theme();
        let mut ui = Ui::new(&mut self.scene, &mut self.text, theme, &self.input, &mut self.state, Instant::now());
        crate::chrome::build(&mut ui, &mut self.shell, 1000.0, 800.0, &mut actions);
        let outcome = ui.finish();
        (self.animates, self.wake) = (outcome.animates, outcome.wake);
        self.input.end_frame();
        self.acted = outcome.redraw || !actions.iter().all(Action::is_report);
        actions.into_iter().filter_map(|a| if let Action::PageInput { event, .. } = a { Some(event) } else { None }).collect()
    }

    fn view(&self) -> Rect {
        self.shell.views[&self.tab].0
    }

    fn id(&self, id: &str) -> NodeId {
        let doc = self.shell.page_of(self.tab).unwrap().1.document.clone();
        doc.descendants(oxide_html::Document::ROOT).find(|&n| doc.element(n).is_some_and(|e| e.id.as_deref() == Some(id))).unwrap()
    }

    /// Points at (x, y) of the page.
    fn point(&mut self, x: f32, y: f32) {
        let v = self.view();
        self.input.mouse = Some(Point { x: v.x + x, y: v.y + y });
        self.input.mouse_moved = true;
    }

    fn wheel(&mut self, x: f32, y: f32, dy: f32) {
        self.point(x, y);
        self.input.scroll = dy;
        self.frame();
    }

    fn at(&self, id: &str) -> f32 {
        let nav = self.shell.browser.tab(self.tab).unwrap().nav;
        self.shell.scrolling.positions(self.tab, nav).get(&self.id(id)).map_or(0.0, |p| p.1)
    }

    fn page_at(&self) -> f32 {
        self.shell.page_scroll.get(&self.tab).copied().unwrap_or(0.0)
    }
}

/// There is one list for the window: a tab in the background can't close another's.
#[test]
fn only_a_page_on_screen_opens_a_list() {
    let mut w = Window::new("<select id=s><option>a<option>b</select>");
    let (tab, node) = (w.tab, w.id("s"));
    let nav = w.shell.browser.tab(tab).unwrap().nav;
    assert!(!w.shell.open_select_for_page(tab, nav + 1, node) && w.shell.select.is_none());
    assert!(w.shell.open_select_for_page(tab, nav, node) && w.shell.select.is_some());
    w.shell.browser.open_tab("oxide://about");
    assert!(!w.shell.open_select_for_page(tab, nav, node));
    assert!(w.shell.select.take().is_some(), "the list that was open stays");
    assert!(!w.shell.open_select_for_page(tab, nav, node) && w.shell.select.is_none());
}

#[test]
fn a_page_come_back_to_is_where_it_was() {
    let mut w = Window::new("<div style='height:3000px'></div>");
    w.shell.come_back_to(w.tab, 500.0);
    w.frame();
    assert_eq!(w.page_at(), 500.0);
    // Not longer than the user wants.
    w.shell.come_back_to(w.tab, 9000.0);
    w.wheel(20.0, 50.0, -48.0);
    w.frame();
    assert!(w.shell.coming_back.is_empty());
}

const LIST: &str = "<div id=l style='height:100px;overflow:auto'><div style='height:300px'></div></div><div style='height:3000px'></div>";

#[test]
fn the_wheel_scrolls_what_is_under_it() {
    let mut w = Window::new(LIST);
    w.wheel(20.0, 50.0, 48.0);
    assert_eq!((w.at("l"), w.page_at()), (48.0, 0.0));
    assert_eq!(w.shell.scrolling.take_changed(), [(w.tab, w.id("l"), (0.0, 48.0))], "the page hears about it");
    w.wheel(20.0, 400.0, 48.0);
    assert_eq!((w.at("l"), w.page_at()), (48.0, 48.0), "beside the list the page scrolls");
}

#[test]
fn the_wheel_waits_where_the_page_may_want_it() {
    let mut w = Window::new(LIST);
    let nav = w.shell.browser.tab(w.tab).unwrap().nav;
    let l = w.id("l");
    w.shell.scrolling.ask(w.tab, nav, PointerAsk::WheelListeners(vec![l]));
    for (scroll, end) in [(false, 0.0), (true, 48.0)] {
        w.wheel(20.0, 50.0, 48.0);
        let id = w.shell.scrolling.take_wheels()[0].id.expect("the page is asked");
        w.shell.scrolling.ask(w.tab, nav, PointerAsk::WheelDone { id, scroll });
        w.frame();
        assert_eq!(w.at("l"), end);
        assert!(!w.shell.scrolling.waiting());
    }
}

/// In split view a turn that waited is for the side it was over.
#[test]
fn the_wheel_that_waited_scrolls_its_own_side() {
    let mut w = Window::new(LIST);
    let (right, left) = (w.tab, Window::add(&mut w.shell, "<div style='height:3000px'></div>"));
    w.shell.browser.activate(left);
    w.shell.browser.workspaces[w.shell.browser.active_workspace].split = Some(right);
    // The sides slide to their places.
    let end = Instant::now() + std::time::Duration::from_secs(5);
    let wide = |w: &Window, t| w.shell.views.get(&t).map_or(0.0, |v| v.0.w);
    while Instant::now() < end && (wide(&w, right) == 0.0 || (wide(&w, right) - wide(&w, left)).abs() > 2.0) {
        std::thread::sleep(std::time::Duration::from_millis(10));
        w.frame();
    }
    let v = w.view();
    assert!(v.x > w.shell.views[&left].0.right() - 1.0, "beside each other");
    let nav = w.shell.browser.tab(right).unwrap().nav;
    w.shell.scrolling.ask(right, nav, PointerAsk::WheelListeners(vec![oxide_html::Document::ROOT]));
    w.wheel(20.0, 400.0, 48.0);
    let id = w.shell.scrolling.take_wheels()[0].id.expect("the page is asked");
    w.shell.scrolling.ask(right, nav, PointerAsk::WheelDone { id, scroll: true });
    w.frame();
    assert_eq!((w.page_at(), w.shell.page_scroll.get(&left).copied().unwrap_or(0.0)), (48.0, 0.0));
}

#[test]
fn what_covers_text_is_painted_over_it() {
    let w = Window::new(
        "<div style='height:40px'>under</div>\
         <div style='position:absolute;top:0;width:200px;height:40px;background:red'>over</div>",
    );
    let v = w.view();
    let layer = |x: f32| {
        let on = |t: &oxide_gfx::TextItem| t.x >= v.x + x && t.y >= v.y && t.y < v.y + 40.0;
        w.scene.layers().iter().enumerate().filter(|(_, l)| l.text.iter().any(on)).map(|(i, _)| i).collect::<Vec<_>>()
    };
    let texts = layer(0.0);
    assert_eq!(texts.len(), 2, "each text has its layer");
    let red = |q: &oxide_gfx::Quad| q.covers().is_some_and(|r| (r.w, r.h) == (200.0, 40.0));
    let boxed = w.scene.layers().iter().position(|l| l.under.iter().any(red)).unwrap();
    assert_eq!(boxed, texts[1], "the box is above the first text and below its own");
}

#[test]
fn a_press_in_the_page_reports_until_its_release() {
    let mut w = Window::new("<div id=a style='height:100px'></div>");
    let a = w.id("a");
    w.point(20.0, 50.0);
    w.frame();
    (w.input.pressed, w.input.down) = (true, true);
    assert!(w.frame().contains(&PageEvent::Down(Some(a), 0)));
    // Out of the window's page and up there.
    w.input.mouse = Some(Point { x: 500.0, y: 2.0 });
    w.input.mouse_moved = true;
    w.frame();
    (w.input.released, w.input.down) = (true, false);
    let events = w.frame();
    assert!(events.contains(&PageEvent::Up(None, 0)), "{events:?}");
}

/// The menu on a link acts for the page it was opened on, and goes with it.
#[test]
fn a_menu_belongs_to_its_page() {
    use crate::page_menu::{MenuAction, PageMenu};
    let mut w = Window::new("<p>x");
    let nav = w.shell.browser.tab(w.tab).unwrap().nav;
    let link = oxide_net::Url::parse("https://site.example/a.zip").unwrap();
    let plain = PageMenu::new(w.tab, nav, None, None, Point { x: 0.0, y: 0.0 });
    assert!(plain.rows.iter().any(|r| r.1 == MenuAction::SavePage));
    // Asked for at the window's edge, it still fits in it.
    let mut menu = PageMenu::new(w.tab, nav, Some(link.clone()), None, Point { x: 999.0, y: 799.0 });
    assert!(menu.choose().is_none());
    menu.step(1);
    menu.step(1);
    let chosen = menu.choose();
    assert!(matches!(&chosen, Some(Action::PageMenu { act: MenuAction::Save(u), .. }) if *u == link), "{chosen:?}");
    w.shell.page_menu = Some(menu.clone());
    w.frame();
    assert!(w.shell.page_menu.is_some());
    w.shell.page_menu = Some(PageMenu { nav: nav + 1, ..menu.clone() });
    w.frame();
    assert!(w.shell.page_menu.is_none(), "its page is gone");
    w.shell.page_menu = Some(menu);
    w.frame();
    w.point(20.0, 300.0);
    w.frame();
    (w.input.pressed, w.input.down) = (true, true);
    w.frame();
    assert!(w.shell.page_menu.is_none(), "a click elsewhere closes it");
}

/// The downloads list comes up by itself, once, and is drawn in every state.
#[test]
fn the_downloads_list_shows_new_ones() {
    use oxide_core::downloads::{DownloadId, Item, State};
    let mut w = Window::new("<p>x");
    let item = |id: u64, state: State| Item {
        id: DownloadId(id),
        name: format!("{}.exe", "long name ".repeat(20)),
        from: "site.example".into(),
        url: "https://site.example/a".into(),
        path: None,
        received: 10,
        total: Some(20),
        state,
        program: true,
        speed: 3.0,
        finished: None,
        asked: None,
        choose: false,
        part: None,
    };
    let all = vec![
        item(5, State::Asking),
        item(4, State::Running),
        item(3, State::Done),
        item(2, State::Cancelled),
        item(1, State::Failed("the disk is full".into())),
    ];
    w.shell.downloads.set(all[2..].to_vec());
    assert!(!w.shell.downloads.open, "finished ones are no news");
    w.shell.downloads.set(all.clone());
    assert!(w.shell.downloads.open);
    w.shell.downloads.confirm = Some(DownloadId(3));
    std::thread::sleep(std::time::Duration::from_millis(5));
    for _ in 0..40 {
        w.frame();
        std::thread::sleep(std::time::Duration::from_millis(8));
    }
    w.shell.downloads.open = false;
    w.shell.downloads.set(all[1..].to_vec());
    assert!(!w.shell.downloads.open && w.shell.downloads.confirm.is_some());
    w.shell.downloads.set(Vec::new());
    assert!(w.shell.downloads.confirm.is_none());
}

/// `transform` and `opacity` move without a layout; what needs one gets it, and only what
/// is on screen has frames painted.
#[test]
fn pages_move() {
    let css = "<style>@keyframes m { from { transform: translateX(0px); opacity: 1 } to { transform: translateX(400px); opacity: 0.5 } }\
        @keyframes w { from { width: 0px } to { width: 400px } } div { height: 20px; background: rgb(255,0,0) }</style>";
    let mut w = Window::new(&format!("{css}<div id=a style='width:40px;animation:m 100s linear -50s infinite'></div>"));
    let red = |w: &Window| {
        let quads = w.scene.layers().iter().flat_map(|l| &l.under).map(|q| q.looks());
        let mut red = quads.filter(|(r, [red, g, b, _])| r.h == 20.0 && *red > 0.3 && *g < 0.05 && *b < 0.05);
        red.next().map(|(r, c)| (r.x - w.view().x, r.w, c[3]))
    };
    let page = w.shell.page_of(w.tab).unwrap().1.clone();
    // Its page is as loaded, without a broker: the browser's part starts here.
    let animate = |w: &mut Window, page: &Arc<oxide_core::page::Page>| {
        let mut t = oxide_css::animate::Timeline::default();
        let now = oxide_css::animate::clock();
        t.restyled(now, oxide_css::animate::Restyled { old: None, new: &page.styles, doc: &page.document, seen: &[], scripts: None });
        let page = Arc::new(oxide_core::page::Page { animations: t.animations().clone(), ..(**page).clone() });
        let nav = w.shell.browser.tab(w.tab).unwrap().nav;
        w.shell.browser.apply_load_event(LoadEvent::Updated { tab: w.tab, nav, page });
    };
    animate(&mut w, &page);
    w.frame();
    let before = w.shell.layouts[&w.tab].list.clone();
    let (x, width, alpha) = red(&w).unwrap();
    assert!((200.0..202.0).contains(&x) && width == 40.0 && (0.74..=0.75).contains(&alpha), "{x} {width} {alpha}");
    assert!(w.animates, "the next frame is due");
    std::thread::sleep(std::time::Duration::from_millis(300));
    w.frame();
    assert!(red(&w).unwrap().0 > x + 1.0);
    assert!(Arc::ptr_eq(&before, &w.shell.layouts[&w.tab].list), "no layout was needed");

    let mut w = Window::new(&format!("{css}<div id=a style='animation:w 100s linear -50s infinite'></div><p style='height:5000px'></p>"));
    let page = w.shell.page_of(w.tab).unwrap().1.clone();
    animate(&mut w, &page);
    w.frame();
    let width = red(&w).unwrap().1;
    assert!((200.0..202.0).contains(&width), "{width}");
    std::thread::sleep(std::time::Duration::from_millis(300));
    w.frame();
    assert!(red(&w).unwrap().1 > width + 1.0 && w.animates);

    // Out of view, what only moves costs nothing.
    let mut w = Window::new(&format!("{css}<p style='height:3000px'></p><div style='animation:m 100s linear infinite'></div>"));
    let page = w.shell.page_of(w.tab).unwrap().1.clone();
    animate(&mut w, &page);
    w.frame();
    w.frame();
    assert!(!w.animates && w.wake.is_none() && !w.acted, "a page at rest takes no frames");
}

/// Larger pages are laid out for less room, and what the user points at is still that.
#[test]
fn a_page_can_be_larger() {
    let mut w =
        Window::new("<div id=l style='height:100px;overflow:auto'><div style='height:300px'></div></div><div style='height:3000px'></div>");
    let (frame, _) = w.shell.drawn[&w.tab];
    w.shell.settings.set("page.zoom", "200");
    w.frame();
    w.frame();
    let (large, _) = w.shell.drawn[&w.tab];
    assert_eq!((large.w, large.h), (frame.w / 2.0, frame.h / 2.0));
    let tall = w.shell.page_height[&w.tab];
    assert!((3100.0..3200.0).contains(&tall), "in its own px: {tall}");
    // 150 px down in the window is 75 px down in the page, which is the list.
    w.input.mouse = Some(Point { x: frame.x + 50.0, y: frame.y + 150.0 });
    w.input.scroll = 48.0;
    w.frame();
    assert_eq!((w.at("l"), w.page_at()), (24.0, 0.0));
}

/// A field smaller than its caret, and keys that come together with the one that ends it.
#[test]
fn text_fields_take_anything() {
    use crate::text_field::{Options, text_field};
    use crate::ui::{EditKey, id};
    let mut w = Window::new("<p>hi");
    for lines in [false, true] {
        for r in [Rect::new(0.0, 0.0, 8.0, 8.0), Rect::new(0.0, 0.0, 200.0, 30.0)] {
            w.state.focus = Some(id("field"));
            for keys in [vec![EditKey::Insert("a".into())], vec![EditKey::Escape, EditKey::Right { word: false, select: false }]] {
                w.input.keys = keys;
                let mut ui = Ui::new(&mut w.scene, &mut w.text, w.shell.theme(), &w.input, &mut w.state, Instant::now());
                text_field(&mut ui, id("field"), r, "über", Options { lines, ..Default::default() });
                ui.finish();
                w.input.end_frame();
            }
        }
    }
}

/// The gear and the shield are beside the star, and open what they say.
#[test]
fn settings_are_beside_the_star() {
    let mut w = Window::new("<p>hi");
    let top = crate::layout::at(&w.shell.settings, "layout.top");
    let star = top.iter().position(|b| *b == "star").unwrap();
    assert_eq!((top[star - 1], top[star + 1]), ("shield", "settings"));
    w.shell.open_settings(crate::settings::Section::Look);
    w.frame();
    assert_eq!(w.shell.browser.active_tab().unwrap().url(), "oxide://settings");
    let n = w.shell.browser.workspace().tabs.len();
    w.shell.open_settings(crate::settings::Section::Blocker);
    assert_eq!(w.shell.browser.workspace().tabs.len(), n, "one settings page is enough");
}

/// No link of a page leads to the settings.
#[test]
fn a_page_does_not_reach_the_settings() {
    let mut w = Window::new("<a href=oxide://settings>x</a>");
    let tab = w.tab;
    for new_tab in [false, true] {
        w.shell.apply(Action::Navigate { tab, url: "oxide://settings".into(), new_tab }, Instant::now());
        w.frame();
        assert!(w.shell.browser.workspace().tabs.iter().all(|t| !t.url().starts_with("oxide://settings")));
    }
    let nav = w.shell.browser.tab(tab).unwrap().nav;
    assert!(!w.shell.popups.block((tab, nav), "oxide://settings", "a.test".into(), false));
}

/// With another start than last time's tabs, none of those is loaded, and every workspace
/// shows something.
#[test]
fn a_new_start_asks_for_nothing_old() {
    for (how, more, tabs) in [("newtab", false, 1), ("pages", false, 2), ("newtab", true, 0), ("session", false, 9), ("session", true, 0)] {
        // (The last one is a window beside others, which starts with a link.)
        let beside = how == "session" && more;
        let mut old = Browser::with_demo_session();
        old.open_tab("https://secret.test/");
        let b = Browser::from_session(old.session(), Vec::new(), Default::default());
        let mut shell = Shell::with_browser(ThemeMode::Dark, b);
        shell.reduced_motion = false;
        shell.settings.set("start.open", how);
        shell.settings.set("start.pages", "https://one.test/\nhttps://two.test/");
        shell.start(more, beside);
        let asked: Vec<String> = shell.browser.take_load_requests().iter().map(|r| r.url.to_string()).collect();
        assert_eq!(asked.iter().any(|u| u.contains("secret")), how == "session" && !beside, "{how}: {asked:?}");
        if how != "session" || beside {
            assert_eq!(shell.browser.workspace().tabs.len(), tabs);
        }
        let now = shell.browser.active_workspace;
        for (_, w) in shell.browser.workspaces.iter().enumerate().filter(|(i, _)| !more || *i != now) {
            assert!(!w.tabs.is_empty() && w.active.is_some(), "{how}");
        }
    }
}

/// However many buttons are there, the address has its place, and so has the way to the
/// settings.
#[test]
fn buttons_leave_room_for_the_address() {
    let all = crate::layout::button_names().join(" ");
    for (nav, top) in [(all.as_str(), ""), (all.as_str(), all.as_str()), ("", all.as_str())] {
        for width in [640.0, 700.0, 1000.0] {
            let mut w = Window::new("<p>hi");
            for (k, v) in [("layout.address", "top"), ("layout.nav", nav), ("layout.top", top)] {
                assert!(w.shell.settings.set(k, v), "{k}");
            }
            let theme = w.shell.theme();
            let rect = |w: &mut Window, id: crate::ui::Id| {
                (w.state.focus, w.state.focus_visible) = (Some(id), true);
                w.state.focus_rect = None;
                let mut ui = Ui::new(&mut w.scene, &mut w.text, theme, &w.input, &mut w.state, Instant::now());
                crate::chrome::build(&mut ui, &mut w.shell, width, 800.0, &mut Vec::new());
                ui.finish();
                w.state.focus_rect
            };
            let field = rect(&mut w, crate::ui::id("sb.omnibox")).expect("the address");
            assert!(field.w >= 120.0, "{width} {field:?}");
            let end = width - 3.0 * theme.tokens.size.caption_button;
            let gear = ["layout.nav", "layout.top"].iter().find_map(|p| rect(&mut w, crate::ui::id(("button", *p, "settings"))));
            let gear = gear.expect("the settings");
            assert!(gear.right() <= end && field.right() <= end, "{width} {gear:?} {field:?}");
        }
    }
}

/// What another program opens is nobody's: no cookies that are for the site's own links only,
/// and the user is asked before it saves a file.
#[test]
fn a_link_of_another_program_is_from_nobody() {
    let mut w = Window::new("<p>x</p>");
    let n = w.shell.browser.workspace().tabs.len();
    w.shell.browser.take_load_requests();
    w.shell.open_link(&oxide_net::Url::parse("https://bank.test/pay?to=1").unwrap());
    let tabs = &w.shell.browser.workspace().tabs;
    assert_eq!(tabs.len(), n + 1);
    assert_eq!(w.shell.browser.active_tab().unwrap().url(), "https://bank.test/pay?to=1");
    let asked = w.shell.browser.take_load_requests();
    assert_eq!(asked.len(), 1);
    assert_eq!(asked[0].asked_by.as_deref(), Some(""));
}

// ---------------------------------------------------------------------------------------
// Arranging tabs

mod arranging {
    use oxide_core::{GroupColor, GroupId, Spot, Tab};

    use super::*;
    use crate::arrange::{Do, Dragged, Item, Of, Target};
    use crate::ui::EditKey;

    impl Window {
        /// A window whose tabs are at `side`, with a page in front.
        fn arranged(side: &str) -> Self {
            let mut w = Window::new("<div style='height:3000px'></div>");
            w.shell.reduced_motion = true;
            w.shell.settings.set("layout.tabs", side);
            w.shell.settings.set("layout.side-open", "1");
            for _ in 0..3 {
                w.act();
            }
            w
        }

        /// Draws a frame, and does what the user asked for in it.
        fn act(&mut self) {
            let mut actions = Vec::new();
            let mut ui = Ui::new(&mut self.scene, &mut self.text, self.shell.theme(), &self.input, &mut self.state, Instant::now());
            crate::chrome::build(&mut ui, &mut self.shell, 1600.0, 800.0, &mut actions);
            ui.finish();
            self.input.end_frame();
            for a in actions {
                assert!(!matches!(a, Action::PageInput { event: PageEvent::Down(..) | PageEvent::Up(..), .. }), "a page hears it");
                self.shell.apply(a, Instant::now());
            }
        }

        fn hover(&mut self, at: Point) {
            (self.input.mouse, self.input.mouse_moved) = (Some(at), true);
            self.act();
            self.act();
        }

        fn click(&mut self, at: Point) {
            self.hover(at);
            (self.input.down, self.input.pressed) = (true, true);
            self.act();
            (self.input.down, self.input.released) = (false, true);
            self.act();
            self.act();
        }

        fn right_click(&mut self, at: Point) {
            self.hover(at);
            self.input.other_buttons = vec![(2, true)];
            self.act();
            self.input.other_buttons = vec![(2, false)];
            self.act();
        }

        fn drag(&mut self, from: Point, to: Point) {
            self.hover(from);
            (self.input.down, self.input.pressed) = (true, true);
            self.act();
            self.hover(Point::new((from.x + to.x) * 0.5, (from.y + to.y) * 0.5));
            self.hover(to);
            assert!(self.shell.arrange.drag.is_some_and(|d| d.moving));
            (self.input.down, self.input.released) = (false, true);
            self.act();
            self.act();
            assert!(self.shell.arrange.drag.is_none());
        }

        #[track_caller]
        fn place(&self, what: impl Fn(Item) -> bool) -> Rect {
            self.shell.arrange.places.items.iter().find(|(_, i)| what(*i)).expect("it is drawn").0
        }

        #[track_caller]
        fn tab_at(&self, t: TabId) -> Rect {
            self.place(|i| matches!(i, Item::Tab(o, _) | Item::Pin(o) if o == t))
        }

        fn choose(&mut self, label: &str) {
            let menu = self.shell.arrange.menu.clone().expect("a menu is open");
            let rows = menu.rows(&self.shell);
            let i = rows.iter().position(|r| r.label == label).unwrap_or_else(|| panic!("{label} isn't in {rows:?}"));
            // Where the pointer finds the row.
            let (mut found, id) = (None, crate::ui::id(("tabmenu.row", i)));
            for y in 0..200 {
                for x in [menu.at.map_or(self.shell.arrange.places.header.x, |a| a.x) + 20.0, 1560.0] {
                    self.input.mouse = Some(Point::new(x, y as f32 * 4.0));
                    self.act();
                    if self.state.hot == Some(id) {
                        found = self.input.mouse;
                    }
                }
                if found.is_some() {
                    break;
                }
            }
            self.click(found.expect("the row is on screen"));
        }
    }

    fn middle(r: Rect) -> Point {
        r.center()
    }

    fn list(w: &Window) -> Vec<(TabId, Option<GroupId>)> {
        w.shell.browser.workspace().tabs.iter().map(|t: &Tab| (t.id, t.group)).collect()
    }

    fn pins(w: &Window) -> Vec<TabId> {
        w.shell.browser.essentials.iter().map(|t| t.id).collect()
    }

    /// The demo's tabs: three, the three of a group, and one more; the test's own is second
    /// (so the group's are 4 to 6).
    #[test]
    fn tabs_are_dragged() {
        for side in ["left", "right", "top"] {
            let mut w = Window::arranged(side);
            let across = side == "top";
            let t: Vec<TabId> = list(&w).iter().map(|t| t.0).collect();
            let g = w.shell.browser.workspace().groups[0].id;
            let front = w.shell.browser.workspace().active;
            // A bit into something, from where it starts or before its end.
            let near = |r: Rect, by: f32| {
                let (x, y) = if by > 0.0 { (r.x + by, r.y + by) } else { (r.right() + by, r.bottom() + by) };
                if across { Point::new(x, r.center().y) } else { Point::new(r.center().x, y) }
            };
            // Within the list.
            w.drag(middle(w.tab_at(t[2])), near(w.tab_at(t[0]), 5.0));
            assert_eq!(list(&w)[..3].iter().map(|t| t.0).collect::<Vec<_>>(), [t[2], t[0], t[1]], "{side}");
            assert_eq!(w.shell.browser.workspace().active, Some(t[2]), "the one that is pressed comes to the front");
            assert_ne!(front, Some(t[2]));
            // Into a group: onto its name, and between its tabs.
            let name = w.place(|i| i == Item::Group(g));
            w.drag(middle(w.tab_at(t[2])), middle(name));
            assert_eq!(list(&w)[3], (t[2], Some(g)), "{side}");
            w.drag(middle(w.tab_at(t[0])), near(w.tab_at(t[5]), 5.0));
            assert_eq!(list(&w)[4..6], [(t[0], Some(g)), (t[5], Some(g))], "{side}");
            // To its end, and out of it.
            let last = list(&w).iter().rev().find(|t| t.1 == Some(g)).unwrap().0;
            w.drag(middle(w.tab_at(t[2])), near(w.tab_at(last), -5.0));
            assert_eq!(list(&w).iter().rev().find(|t| t.1 == Some(g)).unwrap().0, t[2], "{side}");
            w.drag(middle(w.tab_at(t[2])), near(w.place(|i| i == Item::Group(g)), 3.0));
            assert_eq!(list(&w).iter().find(|o| o.0 == t[2]).unwrap().1, None, "{side}");
            // The first tab of a group leaves it too, as does the only one.
            let first = list(&w).iter().find(|t| t.1 == Some(g)).unwrap().0;
            w.drag(middle(w.tab_at(first)), near(w.place(|i| i == Item::Group(g)), 3.0));
            assert_eq!(list(&w).iter().find(|o| o.0 == first).unwrap().1, None, "{side}");
            w.drag(middle(w.tab_at(first)), middle(w.place(|i| i == Item::Group(g))));
            // Onto the pinned ones, among them, and back.
            let had = pins(&w);
            let left = |r: Rect| Point::new(r.x + 4.0, r.center().y);
            w.drag(middle(w.tab_at(t[1])), left(w.tab_at(had[2])));
            assert_eq!((pins(&w).len(), pins(&w)[2]), (had.len() + 1, t[1]), "{side}");
            w.drag(middle(w.tab_at(t[1])), left(w.tab_at(had[0])));
            assert_eq!(pins(&w)[0], t[1], "{side}");
            // Under the row it is where the pointer is, too.
            let (r, zone) = (w.tab_at(had[1]), w.shell.arrange.places.pins);
            w.drag(middle(w.tab_at(t[1])), Point::new(r.x + 4.0, zone.bottom() - 1.0));
            assert_eq!(pins(&w)[1], t[1], "{side}");
            w.drag(middle(w.tab_at(t[1])), middle(w.place(|i| i == Item::Group(g))));
            assert_eq!((pins(&w), list(&w).iter().find(|o| o.0 == t[1]).unwrap().1), (had, Some(g)), "{side}");
            // Over a page it goes nowhere, and to another workspace over its dot.
            let before = list(&w);
            w.drag(middle(w.tab_at(t[1])), Point::new(500.0, 500.0));
            assert_eq!(list(&w), before, "{side}");
            w.drag(middle(w.tab_at(t[1])), middle(w.place(|i| i == Item::Dot(1))));
            assert!(w.shell.browser.workspaces[1].tabs.iter().any(|o| o.id == t[1]), "{side}");
        }
    }

    /// Without pinned tabs there is a place for the first one.
    #[test]
    fn the_first_tab_is_pinned_above_the_list() {
        for side in ["left", "right", "top"] {
            let mut w = Window::arranged(side);
            for p in pins(&w) {
                w.shell.browser.set_pinned(p, false);
            }
            w.act();
            let t = list(&w)[4].0;
            let to = w.shell.arrange.places.pins;
            w.drag(middle(w.tab_at(t)), Point::new(to.x + 4.0, to.center().y));
            assert_eq!(pins(&w), [t], "{side}");
        }
    }

    #[test]
    fn a_press_alone_drags_nothing() {
        let mut w = Window::arranged("left");
        let (all, t) = (list(&w), list(&w)[4].0);
        let at = middle(w.tab_at(t));
        w.hover(at);
        (w.input.down, w.input.pressed) = (true, true);
        w.act();
        w.hover(Point::new(at.x + 3.0, at.y + 3.0));
        assert!(!w.shell.arrange.is_open());
        (w.input.down, w.input.released) = (false, true);
        w.act();
        w.act();
        assert!(w.shell.arrange.drag.is_none() && list(&w) == all);
        assert_eq!(w.shell.browser.workspace().active, Some(t));
    }

    #[test]
    fn a_tab_has_a_menu() {
        for side in ["left", "right", "top"] {
            let mut w = Window::arranged(side);
            let t = list(&w)[4].0;
            let open = |w: &mut Window| {
                // (Where there are many along the top, the one in front is in sight.)
                w.shell.browser.activate(t);
                w.act();
                w.act();
                w.right_click(middle(w.tab_at(t)));
                assert_eq!(w.shell.arrange.menu.as_ref().map(|m| m.of), Some(Of::Tab(t)));
            };
            open(&mut w);
            w.choose("Pin Tab");
            assert!(w.shell.browser.is_essential(t) && w.shell.arrange.menu.is_none(), "{side}");
            open(&mut w);
            w.choose("Unpin Tab");
            assert_eq!(list(&w)[0].0, t, "{side}");
            open(&mut w);
            w.choose("Mute Tab");
            assert!(w.shell.browser.tab(t).unwrap().muted);
            open(&mut w);
            w.choose("Move to Group");
            w.choose("Rust docs");
            assert!(list(&w).iter().any(|o| o.0 == t && o.1.is_some()), "{side}");
            open(&mut w);
            w.choose("Move to Group");
            w.choose("Back");
            w.choose("Take Out of Group");
            assert!(list(&w).iter().any(|o| o.0 == t && o.1.is_none()), "{side}");
            let n = list(&w).len();
            open(&mut w);
            w.choose("Duplicate Tab");
            assert_eq!(list(&w).len(), n + 1);
            open(&mut w);
            w.choose("Put to Sleep");
            assert!(w.shell.browser.tab(t).unwrap().hibernated && w.shell.browser.workspace().active != Some(t), "{side}");
            open(&mut w);
            w.choose("Close Other Tabs");
            assert_eq!(list(&w), [(t, None)], "{side}");
            open(&mut w);
            w.choose("Move to Workspace");
            w.choose("Work");
            assert!(w.shell.browser.workspaces[1].tabs.iter().any(|o| o.id == t));
            // A press beside a menu closes it, and does nothing else.
            w.shell.browser.switch_workspace(1);
            w.act();
            open(&mut w);
            w.click(Point::new(500.0, 700.0));
            assert!(w.shell.arrange.menu.is_none());
            // The keyboard's key for menus, on what it is at.
            for (at, of) in [(crate::ui::id(("tab", t)), Of::Tab(t)), (crate::ui::id(("ws", 1usize)), Of::Workspace(1))] {
                (w.state.focus, w.state.focus_visible, w.input.menu) = (Some(at), true, true);
                w.act();
                assert_eq!(w.shell.arrange.menu.take().map(|m| m.of), Some(of), "{side}");
            }
        }
    }

    /// A pinned tab can do the same, and a page hears no wheel under a menu.
    #[test]
    fn a_pinned_tab_groups_and_closes_others() {
        let mut w = Window::arranged("left");
        let pin = pins(&w)[1];
        w.shell.apply(Action::Arrange(Do::Menu(Of::Tab(pin), None)), Instant::now());
        w.act();
        let page = w.shell.browser.workspace().active.unwrap();
        w.input.mouse = Some(Point::new(900.0, 600.0));
        w.input.scroll = 200.0;
        w.act();
        assert_eq!(w.shell.page_scroll.get(&page).copied().unwrap_or(0.0), 0.0);
        w.shell.apply(Action::Arrange(Do::NewGroup(pin)), Instant::now());
        assert!(list(&w).iter().any(|t| t.0 == pin && t.1.is_some()) && w.shell.arrange.naming.is_some());
        crate::arrange::cancel(&mut w.shell);
        let pin = pins(&w)[0];
        w.shell.apply(Action::Arrange(Do::CloseOthers(pin)), Instant::now());
        assert!(list(&w).is_empty() && w.shell.browser.workspace().active == Some(pin));
        w.act();
    }

    #[test]
    fn a_new_group_is_named_and_coloured() {
        let mut w = Window::arranged("left");
        let t = list(&w)[0].0;
        w.shell.apply(Action::Arrange(Do::NewGroup(t)), Instant::now());
        w.act();
        let g = list(&w)[0].1.unwrap();
        w.input.keys = vec![EditKey::Insert("Trip".into())];
        w.act();
        let group = |w: &Window| w.shell.browser.workspace().group(g).cloned().unwrap();
        assert_eq!(group(&w).name, "Trip", "what is typed takes the place of the name");
        // The colours come next for the keyboard.
        for _ in 0..3 {
            w.state.cycle_focus(false);
            w.act();
        }
        w.input.activate = true;
        w.act();
        assert_eq!(group(&w).color, GroupColor::Green);
        // It goes round in the panel, not to what is under it.
        for _ in 0..12 {
            w.state.cycle_focus(true);
            w.act();
            assert!(w.state.focus.is_some() && w.shell.arrange.naming.is_some());
            let panel = w.state.focus_rect.unwrap();
            assert!(w.state.focus_order.len() == 9 && panel.w > 0.0, "{:?}", w.state.focus_order.len());
        }
        w.click(Point::new(700.0, 700.0));
        assert!(w.shell.arrange.naming.is_none());
        // Escape takes a new name back.
        w.shell.apply(Action::Arrange(Do::Name(Of::Group(g))), Instant::now());
        w.act();
        w.input.keys = vec![EditKey::Insert("Other".into())];
        w.act();
        w.shell.browser.group_mut(g).unwrap().color = GroupColor::Clay;
        w.input.keys = vec![EditKey::Escape];
        w.act();
        assert!(group(&w).name == "Trip" && group(&w).color == GroupColor::Green && w.shell.arrange.naming.is_none());
        // Folding, and undoing it.
        w.right_click(middle(w.place(|i| i == Item::Group(g))));
        w.choose("Fold");
        assert!(group(&w).collapsed);
        w.right_click(middle(w.place(|i| i == Item::Group(g))));
        w.choose("Ungroup");
        assert_eq!(list(&w)[0], (t, None));
    }

    #[test]
    fn workspaces_are_made_and_go() {
        let mut w = Window::arranged("left");
        w.right_click(middle(w.place(|i| i == Item::Dot(0))));
        w.choose("New Workspace");
        assert_eq!((w.shell.browser.workspaces.len(), w.shell.browser.active_workspace), (4, 3));
        w.act();
        w.input.keys = vec![EditKey::Insert("Trips".into()), EditKey::Enter { ctrl: false }];
        w.act();
        assert!(w.shell.browser.workspace().name == "Trips" && w.shell.arrange.naming.is_none());
        assert_eq!(list(&w).len(), 1);
        // Asked about its tab, the user keeps it.
        w.shell.run(crate::commands::Command::RemoveWorkspace, Instant::now());
        w.act();
        assert_eq!(w.shell.browser.workspaces.len(), 4, "nothing is gone before the answer");
        w.input.activate = true;
        w.act();
        assert_eq!((w.shell.browser.workspaces.len(), list(&w).len(), w.shell.arrange.removing), (3, 2, None));
        // Its own menu, from its name.
        w.click(middle(w.shell.arrange.places.header));
        w.choose("Move Left");
        assert_eq!((w.shell.browser.active_workspace, w.shell.browser.workspace().name.as_str()), (1, "Research"));
        for i in [8, 1] {
            w.shell.run(crate::commands::Command::SwitchWorkspace(i), Instant::now());
            assert_eq!(w.shell.browser.active_workspace, 1);
        }
    }

    /// What a tab, a group or a workspace is called is in the way of nothing.
    #[test]
    fn many_of_everything_fit() {
        for side in ["left", "right", "top"] {
            let mut w = Window::arranged(side);
            for i in 0..40 {
                let t = w.shell.browser.open_tab("oxide://about");
                match i % 4 {
                    0 => w.shell.browser.set_pinned(t, true),
                    1 => {
                        let g = w.shell.browser.new_group(t).unwrap();
                        w.shell.browser.rename_group(g, &"wide ".repeat(12));
                    }
                    _ => {
                        w.shell.browser.add_workspace();
                    }
                }
                w.act();
            }
            // Tabs keep their room, and so do the dots.
            let shown = |w: &Window, f: fn(&Item) -> bool| w.shell.arrange.places.items.iter().filter(|(_, i)| f(i)).count();
            assert!(w.shell.browser.workspaces.len() > 20);
            assert!(shown(&w, |i| matches!(i, Item::Tab(..) | Item::Group(_) | Item::Pin(_))) > 3, "{side}");
            assert!((3..12).contains(&shown(&w, |i| matches!(i, Item::Dot(_)))), "{side}");
            // The list's menu has all of them, and the wheel moves it.
            while w.shell.browser.add_workspace().is_some() {}
            w.shell.apply(Action::Arrange(Do::Menu(Of::Workspace(0), None)), Instant::now());
            w.shell.apply(Action::Arrange(Do::Part(crate::arrange::Part::Workspaces)), Instant::now());
            w.act();
            w.input.scroll = 48.0;
            w.act();
            assert!(w.shell.arrange.menu.is_some(), "{side}");
            w.shell.arrange.menu = None;
            // Let go on the last one in sight, a tab goes after that one, not to the end.
            if side != "top" {
                for _ in 0..30 {
                    w.shell.browser.open_tab("oxide://about");
                }
                w.act();
                let first = list(&w).iter().find(|t| t.1.is_none()).unwrap().0;
                w.shell.browser.activate(first);
                w.act();
                w.act();
                let seen: Vec<TabId> = w
                    .shell
                    .arrange
                    .places
                    .items
                    .iter()
                    .filter_map(|(_, i)| if let Item::Tab(t, None) = i { Some(*t) } else { None })
                    .collect();
                let last = *seen.last().unwrap();
                let r = w.tab_at(last);
                w.drag(middle(w.tab_at(first)), Point::new(r.center().x, (r.center().y + 2.0).min(w.shell.arrange.places.ends.1 - 1.0)));
                let at = |t: TabId| list(&w).iter().position(|o| o.0 == t).unwrap();
                assert!(at(first).abs_diff(at(last)) <= 2 && at(first) + 5 < list(&w).len(), "{side}: {} {}", at(first), at(last));
            }
            let t = list(&w)[1].0;
            for part in [crate::arrange::Part::Main, crate::arrange::Part::Workspaces, crate::arrange::Part::Groups] {
                w.shell.apply(Action::Arrange(Do::Menu(Of::Tab(t), None)), Instant::now());
                w.shell.apply(Action::Arrange(Do::Part(part)), Instant::now());
                w.act();
                assert!(w.shell.arrange.menu.is_some());
            }
            w.shell.apply(Action::Arrange(Do::Drop(Dragged::Tab(t), Target::Spot(Spot::Pinned { before: None }))), Instant::now());
            w.act();
            assert_eq!(pins(&w).last(), Some(&t));
        }
    }
}

// ---- pickers ----

impl Window {
    /// Draws a frame, and returns what the user did in it.
    fn acts(&mut self, keys: &[EditKey]) -> Vec<Action> {
        self.input.keys = keys.to_vec();
        let mut actions = Vec::new();
        let theme = self.shell.theme();
        let mut ui = Ui::new(&mut self.scene, &mut self.text, theme, &self.input, &mut self.state, Instant::now());
        crate::chrome::build(&mut ui, &mut self.shell, 1000.0, 800.0, &mut actions);
        ui.finish();
        self.input.end_frame();
        actions
    }

    /// The same, of what was picked.
    fn picks(&mut self, keys: &[EditKey]) -> Vec<(Option<String>, bool)> {
        let actions = self.acts(keys);
        let picked = |a: Action| {
            let Action::Pick { ref value, done, .. } = a else { return None };
            let value = value.clone();
            self.shell.apply(a, Instant::now());
            Some((value, done))
        };
        actions.into_iter().filter_map(picked).collect()
    }

    fn open(&mut self, id: &str) -> bool {
        let nav = self.shell.browser.tab(self.tab).unwrap().nav;
        let node = self.id(id);
        self.shell.open_picker_for_page(self.tab, nav, node, Point { x: 300.0, y: 300.0 })
    }

    /// Clicks at a point of the window.
    fn click_at(&mut self, x: f32, y: f32) -> Vec<(Option<String>, bool)> {
        self.input.mouse = Some(Point { x, y });
        self.picks(&[]);
        (self.input.pressed, self.input.down) = (true, true);
        let mut out = self.picks(&[]);
        (self.input.released, self.input.down) = (true, false);
        out.extend(self.picks(&[]));
        out
    }
}

const LEFT: EditKey = EditKey::Left { word: false, select: false };
const RIGHT: EditKey = EditKey::Right { word: false, select: false };
const DOWN: EditKey = EditKey::Down { select: false };

#[test]
fn a_date_is_picked_without_typing() {
    let mut w = Window::new(
        "<input id=d type=date value=2024-02-28 min=2024-02-10 max=2024-03-20><input id=t type=datetime-local value=2024-01-31T10:30>",
    );
    assert!(w.open("d") && !w.open("t"), "one at a time");
    // The keyboard: a week on, a day on, and Enter.
    assert!(w.picks(&[]).is_empty() && w.picks(&[DOWN, RIGHT]).is_empty());
    w.input.activate = true;
    assert_eq!(w.picks(&[]), [(Some("2024-03-07".into()), true)]);
    assert!(w.shell.picker.is_none());
    // Not past what the page takes.
    w.open("d");
    w.picks(&[]);
    w.picks(&[EditKey::PageDown, EditKey::PageDown, EditKey::PageDown]);
    w.input.activate = true;
    assert_eq!(w.picks(&[]), [(Some("2024-03-20".into()), true)]);
    // The mouse: somewhere among the days of February (weeks begin on a Sunday or Monday).
    w.open("d");
    w.picks(&[]);
    let area = w.shell.with_scrolled(w.tab, |l, s| l.geometry.box_of(w.id("d"), s)).flatten().unwrap();
    let v = w.view();
    let (x, top) = (v.x + area.x + 12.0, v.y + area.y + area.h + 4.0 + 12.0);
    let out = w.click_at(x + 3.5 * 32.0, top + 32.0 + 16.0 + 2.5 * 32.0);
    assert!(out.len() == 1 && out[0].1 && out[0].0.as_deref().is_some_and(|d| d.starts_with("2024-02-1")), "{out:?}");
    // A press outside leaves the value as it is.
    w.open("t");
    w.picks(&[]);
    assert_eq!(w.click_at(900.0, 700.0), [(None, true)]);
}

#[test]
fn colours_change_as_they_are_mixed() {
    let mut w = Window::new("<input id=c type=color value=#ff0000><input id=off type=color disabled><input id=text>");
    assert!(!w.open("off") && !w.open("text"));
    assert!(w.open("c"));
    w.picks(&[]);
    let out = w.picks(&[RIGHT]);
    assert!(out.len() == 1 && !out[0].1 && out[0].0.as_deref().is_some_and(|c| c.starts_with("#ff") && c != "#ff0000"), "{out:?}");
    assert!(w.shell.picker.is_some());
    w.picks(&[LEFT]);
    // Lightness.
    w.state.cycle_focus(false);
    w.state.cycle_focus(false);
    assert_eq!(w.picks(&[EditKey::End { all: false, select: false }]), [(Some("#ffffff".into()), false)]);
    // Another tab in front: it is gone.
    w.shell.browser.open_tab("oxide://about");
    assert_eq!(w.picks(&[]), [(None, true)]);
}

/// A page names its limits, and they can be anything.
#[test]
fn odd_dates_harm_nothing() {
    let odd = ["", "9999-12-31", "0001-01-01", "4294967295-12-31", "99999999999999999999-01-01", "é", "-1", "2024-13-01"];
    for ty in ["date", "month", "week", "time", "datetime-local"] {
        for min in odd {
            let step = ["1e-300", "1e300", "NaN", "0", "7200"][min.len() % 5];
            let mut w = Window::new(&format!("<input id=d type={ty} min='{min}' max='{}' step={step} value='{min}'>", odd[min.len() % 8]));
            assert!(w.open("d"));
            w.picks(&[]);
            for k in [EditKey::PageUp, EditKey::PageDown, DOWN, EditKey::Home { all: false, select: false }, RIGHT] {
                w.picks(&vec![k; 40]);
            }
            w.input.activate = true;
            w.picks(&[]);
        }
    }
}

#[test]
fn list_boxes_have_no_popup() {
    let mut w = Window::new("<select id=l multiple><option>a<option>b</select><select id=o><option>a</select>");
    let nav = w.shell.browser.tab(w.tab).unwrap().nav;
    let (list, one) = (w.id("l"), w.id("o"));
    w.shell.open_select_for_page(w.tab, nav, list);
    assert!(w.shell.select.is_none());
    w.shell.open_select_for_page(w.tab, nav, one);
    assert!(w.shell.select.is_some());
}

/// A file that is dropped goes to the innermost page under the pointer.
#[test]
fn drops_land_where_they_fall() {
    let mut w = Window::new("<input id=f type=file style='position:absolute;left:0;top:200px;width:300px;height:40px'>");
    w.frame();
    let v = w.view();
    let (tab, node, at) = crate::scrolling::page_at(&w.shell, Point { x: v.x + 20.0, y: v.y + 210.0 }).unwrap();
    assert_eq!((tab, node), (w.tab, Some(w.id("f"))));
    assert_eq!(at, (20.0, 210.0));
    assert!(crate::scrolling::page_at(&w.shell, Point { x: -5.0, y: 0.0 }).is_none());
    // Also on a page the user has made larger.
    w.shell.settings.set("page.zoom", "200");
    w.frame();
    w.frame();
    let v = w.view();
    let (_, node, at) = crate::scrolling::page_at(&w.shell, Point { x: (v.x + 20.0) * 2.0, y: (v.y + 210.0) * 2.0 }).unwrap();
    assert_eq!((node, at), (Some(w.id("f")), (20.0, 210.0)));
}

// ---- sites without protection ----

/// The button is the window's own: it is there for one error only, and what a page shows or
/// says never comes to the same.
#[test]
fn a_site_can_be_opened_without_protection() {
    use oxide_core::page::PageError;
    use oxide_net::NetError;
    let press = |w: &mut Window, key: &str| {
        w.state.focus = Some(crate::ui::id((key, w.tab)));
        w.state.focus_visible = true;
        w.input.activate = true;
        w.acts(&[])
    };
    let mut w = Window::new("<button autofocus>Open without protection</button>");
    let allows = |a: &[Action]| a.iter().any(|a| matches!(a, Action::AllowPlain(_)));
    assert!(!allows(&press(&mut w, "plain")), "a page has none");
    for (err, there) in
        [(NetError::HttpsOnly("old.test".into()), true), (NetError::Dns("old.test".into()), false), (NetError::Tls("x".into()), false)]
    {
        w.shell.browser.tab_mut(w.tab).unwrap().load = oxide_core::LoadState::Failed(PageError::Net(err));
        w.frame();
        assert_eq!(allows(&press(&mut w, "plain")), there);
    }
}

/// What is typed goes to the tab the user sees, not to one they clicked in before.
#[test]
fn keys_go_to_the_tab_in_front() {
    let mut w = Window::new("<input>");
    let (first, s) = (w.tab, &mut w.shell);
    assert_eq!(s.key_target(Some(first)), Some(first));
    let second = s.browser.open_tab("https://other.test/");
    assert_eq!(s.key_target(Some(first)), Some(second));
    s.browser.workspace_mut().split = Some(first);
    assert_eq!(s.key_target(Some(first)), Some(second), "both are seen, but this one is in use");
    s.browser.activate(first);
    assert_eq!(s.key_target(Some(first)), Some(first));
    s.browser.activate(second);
    // A frame that is gone has no keyboard.
    let gone = TabId(oxide_core::frames::FRAME_ID_BASE + 7);
    assert_eq!(s.key_target(Some(gone)), Some(second));
}

mod pictures {
    use super::*;
    use oxide_core::ipc::Blob;
    use oxide_core::page::Page;
    use oxide_core::picture::{Movement, Picture, PictureJob, PictureKind};
    use oxide_gfx::ImageDraw;

    /// Every picture is 40 by 20 and has three frames of 0.1 s.
    fn answers(w: &Window) {
        let page = w.shell.page_of(w.tab).unwrap().1.clone();
        let store = Arc::downgrade(&page.images);
        page.images.open(move |job| {
            let Some(store) = store.upgrade() else { return };
            match job {
                PictureJob::Decode { id, .. } => {
                    let (width, height, pixels) = (40.0, 20.0, Blob(vec![200; 40 * 20 * 4]));
                    let moving = Some(Movement { plays: None, delay: 100 });
                    store.answer(
                        id,
                        Some(Picture { width, height, raster_width: 40, raster_height: 20, pixels, moving, shape_only: false }),
                    );
                }
                PictureJob::Frames { id, from, count } => {
                    // (Not while the store asks.)
                    std::thread::spawn(move || {
                        for index in from..from + count {
                            if index == 3 {
                                store.frame_end(id, 3);
                                return;
                            }
                            store.frame(id, index, 100, vec![index as u8; 40 * 20 * 4]);
                        }
                    });
                }
                PictureJob::Forget(_) => {}
            }
        });
    }

    /// A page whose pictures are all there.
    fn window(html: &str) -> Window {
        let mut w = Window::new(html);
        answers(&w);
        let page = w.shell.page_of(w.tab).unwrap().1.clone();
        let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
        for url in oxide_core::image::image_urls(&page) {
            // (Answered at once.)
            let there = std::pin::pin!(page.images.decode(url, vec![0], PictureKind::Raster, true)).poll(&mut cx);
            assert_eq!(there, std::task::Poll::Ready(Some((40.0, 20.0))));
        }
        w.frame();
        w.frame();
        w
    }

    /// The page's pictures as painted: places in the page, and which part of the texture.
    fn painted(w: &Window) -> Vec<(ImageDraw, (f32, f32, f32, f32))> {
        let v = w.view();
        let all = w.scene.layers().iter().flat_map(|l| &l.images).map(|(_, d)| d.clone());
        let pages = all.filter(|d| (d.width, d.height) == (40, 20) || d.id >> 63 == 1);
        pages.map(|d| (d.clone(), (d.rect.x - v.x, d.rect.y - v.y, d.rect.w, d.rect.h))).collect()
    }

    fn places(w: &Window) -> Vec<(f32, f32, f32, f32)> {
        painted(w).into_iter().map(|d| d.1).collect()
    }

    const PIC: &str = "https://p.test/a.gif";

    fn update(w: &mut Window, change: impl FnOnce(&mut Page)) {
        let mut page = (*w.shell.page_of(w.tab).unwrap().1).clone();
        change(&mut page);
        let nav = w.shell.browser.tab(w.tab).unwrap().nav;
        w.shell.browser.apply_load_event(LoadEvent::Updated { tab: w.tab, nav, page: Arc::new(page) });
    }

    #[test]
    fn moving_ones_take_a_frame_each_time_they_change() {
        for html in [format!("<img src={PIC}>"), format!("<div style='width:40px;height:20px;background:url({PIC})'></div>")] {
            let mut w = window(&html);
            let layout = w.shell.layouts[&w.tab].list.clone();
            let version = |w: &Window| painted(w)[0].0.version;
            let mut seen = vec![version(&w)];
            for _ in 0..12 {
                // Between two of its frames there is nothing to paint.
                let next = w.wake.expect("another frame is due");
                assert!(!w.animates && !w.acted && next <= Instant::now() + std::time::Duration::from_millis(101));
                std::thread::sleep(next.saturating_duration_since(Instant::now()) + std::time::Duration::from_millis(3));
                w.frame();
                if w.wake.is_none() {
                    // The frame wasn't there yet: its coming wakes the window.
                    std::thread::sleep(std::time::Duration::from_millis(20));
                    w.frame();
                }
                seen.push(version(&w));
            }
            assert!(seen.windows(2).all(|v| v[1] == (v[0] + 1) % 3), "{seen:?}");
            assert_eq!(painted(&w).iter().map(|d| d.0.id).collect::<std::collections::HashSet<_>>().len(), 1, "one texture");
            assert!(Arc::ptr_eq(&layout, &w.shell.layouts[&w.tab].list), "no layout was needed");
            // Someone who wants less motion: it stands still.
            update(&mut w, |p| p.media.reduced_motion = true);
            w.frame();
            w.frame();
            assert!(w.wake.is_none() && !w.animates && version(&w) == 0);
        }
    }

    #[test]
    fn out_of_view_they_cost_nothing() {
        let far = "<p style='height:3000px'></p>";
        for html in [
            format!("{far}<img src={PIC}>"),
            format!("{far}<div style='width:40px;height:20px;background:url({PIC})'></div>"),
            // Beside the page, cut off, and scrolled away in a box.
            format!("<img src={PIC} style='position:absolute;left:-100px'>"),
            format!("<div style='overflow:hidden;height:30px'><p style='height:90px'></p><img src={PIC}></div>"),
            format!(
                "<div style='overflow:hidden;width:30px'><div style='margin-left:50px;width:40px;height:20px;background:url({PIC})'></div></div>"
            ),
        ] {
            let w = window(&html);
            assert!(w.wake.is_none() && !w.animates && !w.acted, "{html}");
        }
        // In a tab that isn't shown.
        let mut w = window(&format!("<img src={PIC}>"));
        assert!(w.wake.is_some());
        let first = w.tab;
        Window::add(&mut w.shell, "<p>other</p>");
        w.frame();
        w.frame();
        w.frame();
        assert!(w.wake.is_none() && !w.animates, "{first:?}");
    }

    #[test]
    fn pictures_fit_their_box() {
        let at = |css: &str| {
            let w = window(&format!("<img src={PIC} style='display:block;width:100px;height:100px;{css}'>"));
            let (d, place) = painted(&w).remove(0);
            (place, d.clip.w.min(d.round.w), d.radii)
        };
        assert_eq!(at("").0, (0.0, 0.0, 100.0, 100.0));
        assert_eq!(at("object-fit:contain").0, (0.0, 25.0, 100.0, 50.0));
        assert_eq!(at("object-fit:cover").0, (-50.0, 0.0, 200.0, 100.0));
        assert_eq!(at("object-fit:cover").1, 100.0, "cut off at its box");
        assert_eq!(at("object-fit:none").0, (30.0, 40.0, 40.0, 20.0));
        assert_eq!(at("object-fit:scale-down").0, (30.0, 40.0, 40.0, 20.0));
        assert_eq!(at("object-fit:none;object-position:right 5px").0, (60.0, 5.0, 40.0, 20.0));
        let (place, _, radii) = at("object-fit:contain;border-radius:8px;padding:3px;box-sizing:border-box;background:none");
        assert_eq!((place, radii), ((3.0, 26.5, 94.0, 47.0), [5.0; 4]));
    }

    #[test]
    fn dense_pictures_are_smaller() {
        // (Through a window of one pixel to the px.)
        let w = window("<img srcset='https://p.test/a.gif 0.5x'><img src=https://p.test/b.gif>");
        let sizes: Vec<(f32, f32)> = places(&w).iter().map(|p| (p.2, p.3)).collect();
        assert_eq!(sizes, [(80.0, 40.0), (40.0, 20.0)]);
    }

    #[test]
    fn backgrounds_repeat_as_they_say() {
        let at = |css: &str| {
            let w = window(&format!("<div style='width:100px;height:50px;{css}'></div>"));
            painted(&w).into_iter().map(|(d, p)| (p, d.uv)).collect::<Vec<_>>()
        };
        let one = [0.0, 0.0, 1.0, 1.0];
        let bg = |s: &str| at(&format!("background:url({PIC}) {s}"));
        assert_eq!(bg(""), [((0.0, 0.0, 100.0, 50.0), [0.0, 0.0, 2.5, 2.5])]);
        assert_eq!(bg("no-repeat 10px 5px"), [((10.0, 5.0, 40.0, 20.0), one)]);
        assert_eq!(bg("no-repeat right bottom / 20px"), [((80.0, 40.0, 20.0, 10.0), one)]);
        assert_eq!(bg("no-repeat 50% / cover"), [((0.0, 0.0, 100.0, 50.0), one)]);
        // Two fit, with room between them; and three, a little smaller.
        assert_eq!(
            bg("space"),
            [
                ((0.0, 0.0, 40.0, 20.0), one),
                ((60.0, 0.0, 40.0, 20.0), one),
                ((0.0, 30.0, 40.0, 20.0), one),
                ((60.0, 30.0, 40.0, 20.0), one)
            ]
        );
        let (_, uv) = bg("round")[0];
        assert!((uv[2] - 3.0).abs() < 1e-4 && (uv[3] - 3.0).abs() < 1e-4, "{uv:?}");
        // Several, the first in front; and a gradient of a size of its own.
        let all = at(&format!("background:url({PIC}) no-repeat,linear-gradient(red,blue) 0 0 / 10px 10px"));
        assert_eq!(all, [((0.0, 0.0, 100.0, 50.0), [0.0, 0.0, 10.0, 5.0]), ((0.0, 0.0, 40.0, 20.0), one)]);
        // Any number of tiles, and none at all.
        assert_eq!(bg("space 0 0 / 1px 1px;width:3000px;height:3000px").len(), 4096);
        assert_eq!(bg("0 0 / 0 0").len() + bg("0 0 / 1e-30px 1e30px").len(), 0);
        for odd in ["1e30px 1e30px / 1px", "0 0 / 1e30px", "round 0 0 / 1e30px", "space 0 0 / 1e30px 1px", "-1e30px 0"] {
            for (p, _) in bg(odd) {
                assert!([p.0, p.1, p.2, p.3].iter().all(|v| v.is_finite()), "{odd}: {p:?}");
            }
        }
    }

    #[test]
    fn a_fixed_background_stays_where_the_window_is() {
        let mut w = window(&format!("<div style='height:3000px;background:url({PIC}) no-repeat fixed 10px 20px'></div>"));
        assert_eq!(places(&w), [(10.0, 20.0, 40.0, 20.0)]);
        w.wheel(20.0, 50.0, 48.0);
        (0..30).for_each(|_| {
            std::thread::sleep(std::time::Duration::from_millis(16));
            w.frame();
        });
        assert!(w.page_at() > 0.0);
        assert_eq!(places(&w), [(10.0, 20.0, 40.0, 20.0)]);
        // One of the page's scrolls with it.
        let mut w = window(&format!("<body style='height:3000px;background:url({PIC}) no-repeat'>"));
        w.wheel(20.0, 50.0, 10.0);
        (0..30).for_each(|_| {
            std::thread::sleep(std::time::Duration::from_millis(16));
            w.frame();
        });
        assert_eq!((w.page_at(), places(&w)), (10.0, vec![(0.0, -10.0, 40.0, 20.0)]));
    }

    #[test]
    fn what_is_behind_a_dark_page_is_dark() {
        let behind = |css: &str, dark: bool| {
            let mut w = Window::new(&format!("<style>:root{{{css}}}</style><p>x</p>"));
            let media = oxide_css::media::MediaContext { dark, ..Default::default() };
            update(&mut w, |p| {
                p.media = media;
                let sheets: Vec<&oxide_css::Stylesheet> = p.sheets.iter().collect();
                let cx = oxide_css::StyleContext { media, ..Default::default() };
                p.styles = Arc::new(oxide_css::compute_styles(&p.document, &sheets, &cx));
            });
            w.frame();
            w.frame();
            let v = w.view();
            let mut quads = w.scene.layers().iter().flat_map(|l| &l.under).map(|q| q.looks());
            let c = quads.rfind(|(r, _)| r.x == v.x && r.w == v.w && r.h == v.h).unwrap().1;
            c.map(|v| (v * 255.0).round() as u8)
        };
        assert_eq!(behind("color-scheme:light dark", true), [0x12, 0x12, 0x12, 255]);
        assert_eq!(behind("color-scheme:light dark", false), [255; 4]);
        assert_eq!(behind("", true), [255; 4]);
        assert_eq!(behind("color-scheme:dark;background:rgb(1,2,3)", true), [1, 2, 3, 255]);
    }
}

impl Window {
    /// Presses the button at (x, y) of the page, the `clicks`th time in a row, and lets it go
    /// at `to`. Returns what the page is told is selected.
    fn select(&mut self, (x, y): (f32, f32), clicks: u8, to: (f32, f32)) -> Vec<PageEvent> {
        self.point(x, y);
        self.frame();
        (self.input.pressed, self.input.down, self.input.clicks) = (true, true, clicks);
        let mut events = self.frame();
        if to != (x, y) {
            self.point(to.0, to.1);
            events.extend(self.frame());
        }
        (self.input.released, self.input.down) = (true, false);
        events.extend(self.frame());
        self.frame();
        events.into_iter().filter(|e| matches!(e, PageEvent::Select(_))).collect()
    }

    fn selected(&self) -> Option<String> {
        self.shell.selections[&self.tab].text(&self.shell.layouts[&self.tab].list, &self.shell.page_of(self.tab).unwrap().1)
    }

    /// Types into what has the keyboard.
    fn keys(&mut self, keys: Vec<EditKey>) {
        self.input.keys = keys;
        self.frame();
        self.frame();
        self.frame();
    }

    fn find(&mut self, text: &str) -> Option<(usize, usize, bool)> {
        self.shell.run(crate::commands::Command::Find, Instant::now());
        self.keys(vec![EditKey::Insert(text.into())]);
        self.shell.find.tally(self.tab)
    }
}

#[test]
fn clicks_in_a_row_take_words_and_paragraphs() {
    let mut w = Window::new("<p style='margin:0'>one <b>tw</b>o, three</p><p style='margin:0'>next one</p>");
    assert_eq!(w.select((45.0, 9.0), 1, (45.0, 9.0)).len(), 1, "a place is news as well");
    assert_eq!(w.selected(), None);
    w.select((40.0, 9.0), 2, (40.0, 9.0));
    assert_eq!(w.selected().as_deref(), Some("two"));
    w.select((40.0, 9.0), 3, (40.0, 9.0));
    assert_eq!(w.selected().as_deref(), Some("one two, three"));
    // A drag goes on by words, whichever way.
    w.select((40.0, 9.0), 2, (10.0, 9.0));
    assert_eq!(w.selected().as_deref(), Some("one two"));
    w.select((40.0, 9.0), 2, (15.0, 27.0));
    assert_eq!(w.selected().as_deref(), Some("two, three\nnext"));
    // Beside the text it is no word.
    w.select((600.0, 9.0), 2, (600.0, 9.0));
    assert_eq!(w.selected(), None);
}

#[test]
fn what_cant_be_selected_leaves_the_selection_alone() {
    let mut w = Window::new("<p style='margin:0'>some words</p><button style='width:100px;height:30px'>Bold</button>");
    w.select((10.0, 9.0), 2, (10.0, 9.0));
    assert!(w.select((50.0, 30.0), 1, (50.0, 30.0)).is_empty());
    assert_eq!(w.selected().as_deref(), Some("some"));
    // So does a press the page takes for itself.
    w.point(80.0, 9.0);
    w.frame();
    (w.input.pressed, w.input.down, w.input.clicks) = (true, true, 1);
    w.frame();
    w.shell.selections.get_mut(&w.tab).unwrap().press_taken();
    (w.input.released, w.input.down) = (true, false);
    w.frame();
    assert_eq!(w.selected().as_deref(), Some("some"));
}

#[test]
fn find_counts_marks_and_goes_to_hits() {
    let mut w = Window::new(
        "<p>a needle</p><div style='height:3000px'></div><p>Needle <i>nee</i>dle</p>\
         <div id=l style='height:100px;overflow:auto'><div style='height:900px'></div>needle</div>",
    );
    assert_eq!(w.find("needle"), Some((1, 4, false)));
    assert_eq!(w.page_at(), 0.0, "it is in view");
    w.keys(vec![EditKey::Enter { ctrl: false }]);
    assert_eq!(w.shell.find.tally(w.tab), Some((2, 4, false)));
    assert!(w.page_at() > 2000.0);
    w.keys(vec![EditKey::Enter { ctrl: false }]);
    w.keys(vec![EditKey::Enter { ctrl: false }]);
    assert!(w.at("l") > 700.0, "what scrolls in the page scrolls");
    w.shell.run(crate::commands::Command::FindNext, Instant::now());
    w.frame();
    assert_eq!(w.shell.find.tally(w.tab), Some((1, 4, false)), "round it goes");
    w.shell.run(crate::commands::Command::FindPrev, Instant::now());
    w.frame();
    assert_eq!(w.shell.find.tally(w.tab), Some((4, 4, false)));
    // Typing goes on from there, and the page hears nothing of it.
    w.input.keys = vec![EditKey::Insert("s".into())];
    assert_eq!(w.frame(), []);
    w.frame();
    assert_eq!(w.shell.find.tally(w.tab), Some((0, 0, false)));
    w.keys(vec![EditKey::Backspace { word: false }]);
    assert_eq!(w.shell.find.tally(w.tab), Some((4, 4, false)));
    // Capitals.
    w.shell.settings.set("find.case", "1");
    w.frame();
    w.frame();
    assert_eq!(w.shell.find.tally(w.tab).map(|t| t.1), Some(3));
    // Escape closes it, and the keyboard is the page's.
    w.keys(vec![EditKey::Escape]);
    assert!(!w.shell.find.is_open(w.tab) && w.state.focus.is_none() && w.state.editing.is_none());
    assert_eq!(w.selected(), None);
}

/// As many hits as before can be others, and another page has none of the one before.
#[test]
fn hits_are_those_of_the_page_that_is_there() {
    let mut w = Window::new("<p id=a>needle</p><p id=b>needle</p><p id=c>needle</p>");
    w.find("needle");
    w.keys(vec![EditKey::Enter { ctrl: false }]);
    assert_eq!(w.shell.find.tally(w.tab), Some((2, 3, false)));
    let nav = w.shell.browser.tab_any(w.tab).unwrap().nav;
    assert!(w.shell.find.hits(w.tab, nav).is_some());
    assert!(w.shell.find.hits(w.tab, nav + 1).is_none());
}

/// F3 before anything was looked for opens a bar to type in.
#[test]
fn the_next_of_nothing_asks_what_to_find() {
    let mut w = Window::new("<p>needle</p>");
    w.shell.run(crate::commands::Command::FindNext, Instant::now());
    assert!(w.shell.find.takes_keys());
    w.keys(vec![EditKey::Insert("needle".into())]);
    assert_eq!(w.shell.find.tally(w.tab), Some((1, 1, false)));
}

/// The first key after Ctrl+F is for the bar, also when no frame came between.
#[test]
fn the_find_bar_has_the_keyboard_at_once() {
    let mut w = Window::new("<input id=i><p>word");
    w.shell.run(crate::commands::Command::Find, Instant::now());
    assert!(w.shell.find.takes_keys());
    w.keys(vec![EditKey::Insert("w".into())]);
    assert!(!w.shell.find.takes_keys() && w.state.editing.is_some());
    assert_eq!(w.shell.find.tally(w.tab), Some((1, 1, false)));
    // A press in the page gives it to the page; the bar stays.
    w.select((300.0, 300.0), 1, (300.0, 300.0));
    assert!(w.state.focus.is_none() && w.shell.find.is_open(w.tab));
    // Again: what was typed is there, to be typed over.
    assert_eq!(w.find("or"), Some((1, 1, false)));
    // Another tab has none, and nothing typed there goes to this one's.
    let other = Window::add(&mut w.shell, "<p>word");
    w.frame();
    assert!(!w.shell.find.is_open(other) && w.state.focus.is_none());
}

#[test]
fn scripts_scroll_elements_smoothly() {
    use oxide_core::script::PointerAsk;
    let mut w = Window::new("<div id=s style='height:100px;overflow:auto'><div style='height:1000px'>x</div></div>");
    let node = w.id("s");
    let nav = w.shell.page_of(w.tab).unwrap().0;
    let ask = |smooth| PointerAsk::ScrollElement { node, x: 0.0, y: 400.0, revision: 0, smooth };
    let at = |w: &Window| w.shell.scrolling.positions(w.tab, nav).get(&node).map_or(0.0, |p| p.1);
    w.shell.scrolling.ask(w.tab, nav, ask(true));
    w.frame();
    assert!(at(&w) < 400.0 && w.shell.scrolling.gliding());
    std::thread::sleep(std::time::Duration::from_millis(400));
    w.frame();
    assert!(at(&w) == 400.0 && !w.shell.scrolling.gliding());
    w.shell.reduced_motion = true;
    w.frame();
    let back = PointerAsk::ScrollElement { node, x: 0.0, y: 0.0, revision: 0, smooth: true };
    w.shell.scrolling.ask(w.tab, nav, back);
    w.frame();
    assert_eq!(at(&w), 0.0);
}

/// The user has the last word: the wheel stops what a script has set in motion.
#[test]
fn the_wheel_stops_smooth_scrolling() {
    use oxide_core::script::PointerAsk;
    let mut w = Window::new(
        "<div id=s style='height:100px;overflow:auto'><div style='height:1000px'>x</div></div><div style='height:9000px'></div>",
    );
    let (node, nav, tab) = (w.id("s"), w.shell.page_of(w.tab).unwrap().0, w.tab);
    // Past the end is the end, and it is on its way there.
    w.shell.scrolling.ask(tab, nav, PointerAsk::ScrollElement { node, x: 0.0, y: 1e8, revision: 0, smooth: true });
    w.frame();
    w.frame();
    assert!(w.at("s") < 900.0);
    w.wheel(20.0, 50.0, -1.0);
    let at = w.at("s");
    assert!(at < 900.0 && !w.shell.scrolling.gliding());
    std::thread::sleep(std::time::Duration::from_millis(50));
    w.frame();
    assert_eq!(w.at("s"), at);
    // The page itself.
    w.shell.page_scroll.insert(tab, 5000.0);
    w.shell.scroll_glides.insert(tab);
    w.frame();
    std::thread::sleep(std::time::Duration::from_millis(20));
    w.frame();
    let seen = w.shell.views[&tab].1.1;
    assert!(seen < 5000.0);
    w.wheel(20.0, 400.0, -48.0);
    assert!(w.page_at() < seen + 1.0 && w.shell.scroll_glides.is_empty(), "{seen} {}", w.page_at());
}

/// Nothing moves that the user couldn't move: the page would know what is looked for.
#[test]
fn find_scrolls_only_what_the_user_can() {
    let mut w = Window::new(
        "<div id=l style='height:20px;overflow:hidden'><div style='height:900px'></div>needle</div>\
         <div id=m style='height:20px;overflow:auto'><div style='height:900px'></div>needle</div>",
    );
    assert_eq!(w.find("needle").map(|t| t.1), Some(2));
    w.keys(vec![EditKey::Enter { ctrl: false }]);
    assert!(w.at("l") == 0.0 && w.at("m") > 800.0);
}

/// What was selected and found in a page isn't in the next one.
#[test]
fn another_page_has_nothing_selected() {
    let mut w = Window::new("<p style='margin:0'>one two</p>");
    w.select((10.0, 9.0), 2, (10.0, 9.0));
    assert!(w.selected().is_some());
    let page = w.shell.page_of(w.tab).unwrap().1;
    w.shell.browser.navigate(w.tab, "https://other.test/");
    let nav = w.shell.browser.tab(w.tab).unwrap().nav;
    w.shell.browser.apply_load_event(LoadEvent::Done { tab: w.tab, nav, result: Ok(page) });
    w.frame();
    w.frame();
    assert_eq!(w.selected(), None);
}

#[test]
fn many_hits_in_a_line_are_marked_where_they_are() {
    let line = "ab".repeat(3000);
    let mut w = Window::new(&format!("<p style='white-space:nowrap;margin:0'>{line}</p>"));
    let since = Instant::now();
    assert_eq!(w.find("b").map(|t| t.1), Some(3000));
    assert!(since.elapsed().as_secs() < 5);
    let v = w.view();
    let marks: Vec<Rect> = w
        .scene
        .layers()
        .iter()
        .flat_map(|l| &l.under)
        .filter_map(|q| q.covers())
        .filter(|r| r.w > 1.0 && r.w < 14.0 && r.y == v.y)
        .collect();
    assert!((20..200).contains(&marks.len()), "{}", marks.len());
}

#[test]
fn wide_pages_scroll_sideways() {
    let mut w = Window::new("<div id=w style='width:3000px;height:50px'>x</div>");
    w.shell.reduced_motion = true;
    w.point(20.0, 100.0);
    w.input.scroll_x = 100.0;
    w.frame();
    w.frame();
    assert_eq!(w.shell.page_scroll_x.get(&w.tab), Some(&100.0));
    assert_eq!(w.shell.views[&w.tab].1.0, 100.0);
    w.point(20.0, 100.0);
    w.input.scroll_x = 90000.0;
    w.frame();
    w.frame();
    let v = w.view();
    assert_eq!(w.shell.page_scroll_x[&w.tab], 3000.0 - v.w.floor());
    let mut w = Window::new("<style>body{overflow-x:hidden}</style><div style='width:3000px;height:50px'>x</div>");
    w.point(20.0, 100.0);
    w.input.scroll_x = 100.0;
    w.frame();
    w.frame();
    assert_eq!(w.shell.views[&w.tab].1.0, 0.0);
}

// ---------------------------------------------------------------------------------------
// History and bookmarks

mod library {
    use oxide_core::HistoryEntry;
    use oxide_core::bookmarks::{BAR, Edit, OTHER};

    use super::*;
    use crate::commands::Command;
    use crate::library::bookmarks::FileAction;
    use crate::ui::{Id, id};

    const DAY: i64 = 86_400_000;

    fn window() -> Window {
        let mut w = Window::new("<p>x</p>");
        w.shell.reduced_motion = true;
        let now = std::time::SystemTime::now().duration_since(std::time::SystemTime::UNIX_EPOCH).unwrap().as_millis() as i64;
        let entry = |url: &str, title: &str, ago| HistoryEntry { url: url.into(), title: title.into(), visits: 1, last: now - ago };
        w.shell.browser.history = vec![
            entry("https://a.test/one", "First <b>page", 0),
            entry("https://b.test/two", "Second\npage", 1),
            entry("https://old.test/", "Old", 3 * DAY),
        ];
        w.shell.browser.take_profile_changes();
        w
    }

    impl Window {
        /// Draws a frame and does what the user asked for in it; returns what the window is to do.
        fn step(&mut self) -> Vec<FileAction> {
            let mut actions = Vec::new();
            let mut ui = Ui::new(&mut self.scene, &mut self.text, self.shell.theme(), &self.input, &mut self.state, Instant::now());
            crate::chrome::build(&mut ui, &mut self.shell, 1000.0, 800.0, &mut actions);
            ui.finish();
            self.input.end_frame();
            let mut files = Vec::new();
            for a in actions {
                if let Action::MarkFile(f) = &a {
                    files.push(f.clone());
                }
                self.shell.apply(a, Instant::now());
            }
            files
        }

        /// Where something is; `None` if it isn't on the screen.
        fn find_at(&mut self, id: Id) -> Option<Rect> {
            (self.state.focus, self.state.focus_visible, self.state.focus_rect) = (Some(id), true, None);
            self.step();
            let r = self.state.focus_rect;
            self.state.focus = None;
            r
        }

        #[track_caller]
        fn press(&mut self, id: Id) -> Vec<FileAction> {
            let at = self.find_at(id).expect("it is on the screen").center();
            self.tap(at)
        }

        fn tap(&mut self, at: Point) -> Vec<FileAction> {
            (self.input.mouse, self.input.mouse_moved) = (Some(at), true);
            self.step();
            self.step();
            (self.input.down, self.input.pressed) = (true, true);
            self.step();
            (self.input.down, self.input.released) = (false, true);
            let files = self.step();
            self.step();
            files
        }

        fn write(&mut self, text: &str) {
            self.input.keys = vec![EditKey::Insert(text.into())];
            self.step();
            self.step();
        }

        fn open_page(&mut self, cmd: Command) {
            self.shell.run(cmd, Instant::now());
            self.step();
            self.step();
        }

        fn row(&mut self, id: i64) -> Option<Rect> {
            self.find_at(crate::ui::id(("bookmarks.row", id)))
        }

        fn names(&self, folder: i64) -> Vec<String> {
            self.shell.browser.bookmarks.in_folder(folder).map(|m| m.title.clone()).collect()
        }

        fn url(&self) -> String {
            self.shell.browser.active_tab().unwrap().url().to_string()
        }

        fn mark(&mut self, parent: i64, name: &str) -> i64 {
            let next = self.shell.browser.bookmarks.next();
            let edit = match name.strip_prefix('/') {
                Some(f) => Edit::AddFolder { parent, at: None, title: f.into() },
                None => Edit::Add { parent, at: None, url: format!("https://{name}.test/"), title: name.into() },
            };
            assert!(self.shell.edit_bookmarks(edit));
            next
        }

        fn carry(&mut self, from: Point, to: Point) {
            (self.input.mouse, self.input.mouse_moved) = (Some(from), true);
            self.step();
            (self.input.down, self.input.pressed) = (true, true);
            self.step();
            for t in [0.5, 1.0] {
                self.input.mouse = Some(Point::new(from.x + (to.x - from.x) * t, from.y + (to.y - from.y) * t));
                self.input.mouse_moved = true;
                self.step();
            }
            (self.input.down, self.input.released) = (false, true);
            self.step();
            self.step();
        }
    }

    fn day_of(w: &Window, url: &str) -> String {
        let wanted = oxide_core::past::Wanted { most: 100, ..Default::default() };
        let found = oxide_core::past::in_memory(&w.shell.browser.history, &wanted);
        found.visits.into_iter().find(|v| v.url == url).unwrap().day
    }

    fn been(w: &Window) -> Vec<&str> {
        w.shell.browser.history.iter().map(|h| h.url.as_str()).collect()
    }

    #[test]
    fn the_history_is_searched_opened_and_deleted() {
        let mut w = window();
        w.open_page(Command::History);
        assert_eq!(w.url(), "oxide://history");
        assert_eq!(w.shell.browser.active_tab().unwrap().title, "History");
        let row = |w: &Window, url: &str| id(("history.row", (&day_of(w, url), &url.to_string())));
        let (one, old) = (row(&w, "https://a.test/one"), row(&w, "https://old.test/"));
        // What is typed at once is searched for.
        w.write("old");
        assert!(w.find_at(one).is_none() && w.find_at(old).is_some());
        w.press(id("history.search"));
        w.input.keys = vec![EditKey::Escape];
        w.step();
        w.step();
        assert!(w.find_at(one).is_some(), "Escape empties the field");
        // One, by the button at the end of its row.
        let key = (&day_of(&w, "https://b.test/two"), &"https://b.test/two".to_string());
        w.press(id(("history.delete", key)));
        assert_eq!(been(&w), ["https://a.test/one", "https://old.test/"]);
        // A day, which asks first.
        let day = day_of(&w, "https://old.test/");
        w.press(id(("history.day", day.as_str())));
        assert_eq!(been(&w).len(), 2);
        w.press(id(("history.day", day.as_str())));
        assert_eq!(been(&w), ["https://a.test/one"]);
        // And it opens what it shows.
        w.press(one);
        assert_eq!(w.url(), "https://a.test/one");
    }

    #[test]
    fn many_pages_are_deleted_together() {
        let mut w = window();
        w.open_page(Command::History);
        for url in ["https://a.test/one", "https://old.test/"] {
            let key = (&day_of(&w, url), &url.to_string());
            w.press(id(("history.tick", key)));
        }
        w.press(id(("history.chosen", 0usize)));
        assert_eq!(been(&w).len(), 3, "it asks first");
        w.press(id(("history.chosen", 0usize)));
        assert_eq!(been(&w), ["https://b.test/two"]);
        // Those a search found.
        w.press(id("history.search"));
        w.write("second");
        w.press(id(("history.do", 1usize)));
        w.press(id(("history.chosen", 0usize)));
        assert!(been(&w).is_empty());
        // What is deleted isn't proposed either.
        w.shell.palette.show(None, crate::palette::Target::CurrentTab, Instant::now());
        w.shell.palette.insert("b.te");
        w.step();
        assert!(w.shell.palette.completion.is_none());
        assert!(w.shell.palette.items.iter().all(|i| i.kind != "History"));
    }

    #[test]
    fn a_long_history_is_drawn_where_it_is_seen() {
        let mut w = window();
        let last = w.shell.browser.history[0].last;
        w.shell.browser.history = (0..5000)
            .map(|i| HistoryEntry { url: format!("https://p{i}.test/"), title: format!("Page {i}"), visits: 1, last: last - i })
            .collect();
        w.open_page(Command::History);
        let drawn = |w: &Window| w.scene.layers().iter().map(|l| l.text.len()).sum::<usize>();
        assert!(drawn(&w) < 400, "{}", drawn(&w));
        // It gets longer as the user goes on.
        let tab = w.shell.browser.active_tab().unwrap().id;
        let short = w.shell.page_height[&tab];
        w.shell.page_scroll.insert(tab, short);
        for _ in 0..4 {
            w.step();
        }
        assert!(w.shell.page_height[&tab] > short * 1.5);
        assert!(drawn(&w) < 400);
    }

    #[test]
    fn bookmarks_go_into_folders_and_in_order() {
        let mut w = window();
        w.shell.browser.bookmarks = Default::default();
        let ids: Vec<i64> = ["a", "b", "/f", "c"].iter().map(|n| w.mark(BAR, n)).collect();
        w.open_page(Command::Bookmarks);
        let at = |w: &mut Window, i: usize| w.row(ids[i]).unwrap();
        // The last before the first.
        let (from, to) = (at(&mut w, 3).center(), at(&mut w, 0));
        w.carry(from, Point::new(from.x, to.y + 2.0));
        assert_eq!(w.names(BAR), ["c", "a", "b", "f"]);
        assert_eq!(w.url(), "oxide://bookmarks", "a drag opens nothing");
        // Into the folder.
        let (from, to) = (at(&mut w, 0).center(), at(&mut w, 2).center());
        w.carry(from, to);
        assert_eq!((w.names(BAR), w.names(ids[2])), (vec!["c".into(), "b".into(), "f".into()], vec!["a".to_string()]));
        // A press opens the folder, and what is in it can be moved by the keyboard's way as well.
        w.press(id(("bookmarks.row", ids[2])));
        assert!(w.row(ids[0]).is_some() && w.row(ids[1]).is_none());
        w.press(id(("bookmarks.tick", ids[0])));
        w.press(id(("bookmarks.chosen", 1usize)));
        w.press(id(("bookmarks.way", &BAR)));
        w.press(id(("bookmarks.moving", 0usize)));
        assert_eq!(w.names(BAR), ["c", "b", "f", "a"]);
        // By name.
        w.press(id(("bookmarks.do", 1usize)));
        assert_eq!(w.names(BAR), ["f", "a", "b", "c"], "folders first");
        w.press(id(("bookmarks.row", ids[1])));
        assert_eq!(w.url(), "https://b.test/");
    }

    #[test]
    fn a_bookmark_is_renamed_and_deleted() {
        let mut w = window();
        w.shell.browser.bookmarks = Default::default();
        let (a, b) = (w.mark(BAR, "a"), w.mark(BAR, "b"));
        w.open_page(Command::Bookmarks);
        w.press(id(("bookmarks", "edit", a)));
        // The keyboard is at the name, and what is typed takes its place.
        w.write("New <i>name");
        w.press(id(("bookmarks.field", "url", a)));
        w.input.keys = vec![EditKey::SelectAll, EditKey::Insert("javascript://x.test/%0aalert(1)".into())];
        w.step();
        w.step();
        w.press(id(("bookmarks.edit", 0usize)));
        assert_eq!(w.names(BAR), ["a", "b"], "a script is no bookmark");
        w.press(id(("bookmarks.field", "url", a)));
        w.input.keys = vec![EditKey::SelectAll, EditKey::Insert("new.test/x".into()), EditKey::Enter { ctrl: false }];
        w.step();
        w.step();
        let m = w.shell.browser.bookmarks.get(a).unwrap().clone();
        assert_eq!((m.title.as_str(), m.url.as_deref()), ("New <i>name", Some("https://new.test/x")));
        // Up and down without a drag.
        w.press(id(("bookmarks", "edit", a)));
        w.press(id(("bookmarks.edit", 3usize)));
        assert_eq!(w.names(BAR), ["b", "New <i>name"]);
        w.press(id(("bookmarks.edit", 1usize)));
        w.press(id(("bookmarks", "delete", b)));
        assert_eq!(w.names(BAR), ["New <i>name"]);
        // A folder with something in it says what goes.
        let f = w.mark(BAR, "/f");
        w.mark(f, "in");
        w.mark(f, "in2");
        w.press(id(("bookmarks", "delete", f)));
        assert_eq!(w.names(BAR).len(), 2);
        w.press(id(("bookmarks.chosen", 0usize)));
        w.press(id(("bookmarks.chosen", 0usize)));
        assert_eq!(w.names(BAR).len(), 1);
    }

    #[test]
    fn a_new_folder_gets_its_name_and_a_file_comes_in() {
        let mut w = window();
        w.open_page(Command::Bookmarks);
        w.press(id(("bookmarks.do", 0usize)));
        w.write("Recipes");
        w.input.keys = vec![EditKey::Enter { ctrl: false }];
        w.step();
        w.step();
        assert_eq!(w.names(BAR).last().map(String::as_str), Some("Recipes"));
        assert_eq!(w.press(id(("bookmarks.do", 2usize))), [FileAction::Import(None)]);
        assert_eq!(w.press(id(("bookmarks.do", 3usize))), [FileAction::Export(None)]);
        let file = b"<!DOCTYPE NETSCAPE-Bookmark-file-1><DL><DT><H3>F</H3><DL><DT><A HREF=\"https://in.test/\">In</A>\
                     <DT><A HREF=\"javascript:alert(1)\">Bad</A></DL></DL>";
        let read = oxide_core::bookmark_file::read(file).unwrap();
        w.shell.import_bookmarks(read);
        w.step();
        assert_eq!(w.names(OTHER), ["Imported"]);
        assert!(w.shell.browser.is_bookmarked("https://in.test/"));
        assert!(w.shell.bookmarks_page.note.as_deref().is_some_and(|n| n.contains("1 bookmark") && n.contains("1 was left out")));
        // A search finds it wherever it is.
        w.press(id("bookmarks.search"));
        w.write("in.test");
        let of = w.shell.browser.bookmarks.links().find(|(u, _)| *u == "https://in.test/").unwrap().1.id;
        assert!(w.row(of).is_some());
    }

    #[test]
    fn the_bar_opens_bookmarks_and_folders() {
        let mut w = window();
        w.shell.browser.bookmarks = Default::default();
        let (a, f) = (w.mark(BAR, "a"), w.mark(BAR, "/f"));
        let (g, deep) = (w.mark(f, "/g"), w.mark(f, "in"));
        let deepest = w.mark(g, "deep");
        assert!(w.find_at(id(("bar", a))).is_none(), "there is none unless the user wants one");
        let tall = w.view().h;
        w.shell.run(Command::ToggleBookmarksBar, Instant::now());
        w.step();
        w.step();
        assert!(w.view().h < tall && w.view().h > tall - 40.0);
        w.press(id(("bar", a)));
        assert_eq!(w.url(), "https://a.test/");
        let r = w.find_at(id(("bar", f))).unwrap();
        w.press(id(("bar", f)));
        let menu = w.shell.bar_menu.clone().expect("a list");
        // The keyboard goes into the folder in it and back.
        let marks = w.shell.browser.bookmarks.clone();
        let mut m = menu.clone();
        m.step(&marks, 1);
        assert_eq!(m.choose(&marks, false, false), None);
        assert!(matches!(m.choose(&marks, false, false), Some(Action::Go { url, .. }) if url == "https://deep.test/"));
        assert!(m.leave() && !m.leave());
        // With the pointer; the rows take no keyboard focus, so their places are looked for.
        let found = |w: &mut Window, of: i64| {
            (0..60).map(|i| Point::new(r.x + 60.0, r.y + i as f32 * 8.0)).find(|p| {
                w.input.mouse = Some(*p);
                w.step();
                w.state.hot == Some(id(("bar.row", of)))
            })
        };
        let at = found(&mut w, g).expect("the folder");
        w.tap(at);
        let at = found(&mut w, deepest).expect("what is in it");
        w.tap(at);
        assert_eq!(w.url(), "https://deep.test/");
        assert!(w.shell.bar_menu.is_none());
        // A press beside the list only closes it.
        w.press(id(("bar", f)));
        w.tap(Point::new(800.0, 600.0));
        assert!(w.shell.bar_menu.is_none() && w.url() == "https://deep.test/");
        // The other button is for changing it.
        let r = w.find_at(id(("bar", f))).unwrap();
        (w.input.mouse, w.input.mouse_moved) = (Some(r.center()), true);
        w.step();
        w.input.other_buttons = vec![(2, true)];
        w.step();
        w.step();
        assert_eq!(w.url(), "oxide://bookmarks");
        assert!(w.find_at(id(("bookmarks.field", "title", f))).is_some());
        let _ = deep;
    }

    /// More bookmarks than fit are in a list at the end of the bar.
    #[test]
    fn what_does_not_fit_on_the_bar_is_in_a_list() {
        let mut w = window();
        let ids: Vec<i64> = (0..40).map(|i| w.mark(BAR, &format!("mark-number-{i}"))).collect();
        w.shell.settings.set("layout.bookmarks", "1");
        w.step();
        w.step();
        assert!(w.find_at(id(("bar", ids[0]))).is_some() && w.find_at(id(("bar", ids[39]))).is_none());
        w.press(id("bar.more"));
        let mut m = w.shell.bar_menu.clone().expect("a list");
        m.step(&w.shell.browser.bookmarks, -1);
        let last = m.choose(&w.shell.browser.bookmarks, false, true);
        assert!(matches!(last, Some(Action::Go { url, new_tab: true }) if url == "https://mark-number-39.test/"));
    }

    /// No page leads to them, and none of the user's own pages can be shown in one.
    #[test]
    fn pages_do_not_reach_them() {
        let mut w = Window::new("<a href=oxide://bookmarks>x</a><iframe src=oxide://history></iframe>");
        let tab = w.tab;
        for url in ["oxide://history", "oxide://bookmarks", "OXIDE:history"] {
            for new_tab in [false, true] {
                w.shell.apply(Action::Navigate { tab, url: url.into(), new_tab }, Instant::now());
                w.frame();
                assert!(w.shell.browser.workspace().tabs.iter().all(|t| !t.url().to_lowercase().starts_with("oxide:h")));
                assert!(w.shell.browser.workspace().tabs.iter().all(|t| !t.url().starts_with("oxide://b")));
            }
        }
    }

    /// Ctrl+F is the window's own pages' own search, and does nothing to a page later on.
    #[test]
    fn find_is_the_search_of_these_pages() {
        let mut w = window();
        for (cmd, field) in [(Command::History, "history.search"), (Command::Bookmarks, "bookmarks.search")] {
            w.open_page(cmd);
            w.state.focus = None;
            w.shell.run(Command::Find, Instant::now());
            w.step();
            assert_eq!(w.state.focus, Some(id(field)));
            assert!(!w.shell.focus_search);
        }
        w.shell.browser.activate(w.tab);
        w.step();
        w.shell.focus_search = true;
        w.step();
        assert!(!w.shell.focus_search);
    }

    #[test]
    fn the_star_puts_bookmarks_where_the_user_wants() {
        let mut w = window();
        w.shell.browser.bookmarks = Default::default();
        w.shell.settings.set("bookmarks.folder", "other");
        w.shell.run(Command::ToggleBookmark, Instant::now());
        assert_eq!((w.names(BAR).len(), w.names(OTHER).len()), (0, 1));
        assert!(w.shell.is_bookmarked());
        w.shell.run(Command::ToggleBookmark, Instant::now());
        assert!(!w.shell.is_bookmarked() && w.shell.browser.bookmarks.is_empty());
    }
}

/// Turned a quarter to the right, a line of text goes down the right side of its box.
#[test]
fn turned_boxes_are_drawn_apart_and_pointed_at() {
    let style = "position:absolute;left:100px;top:100px;width:100px;height:100px;margin:0;font:16px/20px sans-serif";
    let mut w = Window::new(&format!("<p id=a style='{style};background:rgb(255,0,0);rotate:90deg'><b id=b>one</b> two</p>"));
    let v = w.view();
    let shown = |w: &Window| {
        let d: Vec<_> = w.scene.layers().iter().flat_map(|l| &l.images).filter(|(_, d)| d.turn.is_some()).map(|(_, d)| d.clone()).collect();
        assert_eq!((d.len(), w.scene.groups.len()), (1, 1));
        assert_eq!(d[0].id, w.scene.groups[0].id);
        d[0].clone()
    };
    let d = shown(&w);
    let (m, r) = (d.turn.unwrap().m, d.bounds());
    assert!((m[0].abs() < 1e-5 && (m[1] - 1.0).abs() < 1e-5) && (m[2] + 1.0).abs() < 1e-5, "{m:?}");
    // Its picture has it in it, and little else.
    let (x, y) = (r.x - v.x, r.y - v.y);
    assert!((80.0..=100.0).contains(&x) && (80.0..=100.0).contains(&y), "{r:?}");
    assert!((200.0..220.0).contains(&(x + r.w)) && (200.0..220.0).contains(&(y + r.h)), "{r:?}");
    // The same picture is shown the next time: nothing is painted anew.
    w.frame();
    assert_eq!(shown(&w).id, d.id);

    let (a, b) = (w.id("a"), w.id("b"));
    let mut over = |x: f32, y: f32| {
        w.point(x, y);
        w.frame();
        w.frame().into_iter().find_map(|e| if let PageEvent::Hover(n) = e { Some(n) } else { None }).flatten()
    };
    assert_eq!(over(190.0, 110.0), Some(b));
    assert_eq!(over(110.0, 110.0), Some(a), "its first line isn't at the top");
    assert_ne!(over(210.0, 110.0), Some(a));

    w.select((190.0, 110.0), 2, (190.0, 110.0));
    assert_eq!(w.selected().as_deref(), Some("one"));
    w.select((190.0, 110.0), 2, (190.0, 145.0));
    assert_eq!(w.selected().as_deref(), Some("one two"));
}

#[test]
fn turned_boxes_out_of_view_are_not_drawn() {
    let mut w = Window::new("<div style='height:3000px'></div><div style='rotate:45deg;height:50px;width:50px'>x</div>");
    assert!(w.scene.groups.is_empty());
    w.shell.page_scroll.insert(w.tab, 3000.0);
    w.shell.scroll_jumps.insert(w.tab);
    w.frame();
    w.frame();
    assert_eq!(w.scene.groups.len(), 1);
}

/// What a turned box in a turned box is, and what is over one.
#[test]
fn turned_boxes_nest_and_keep_their_order() {
    let mut w = Window::new(
        "<div style='rotate:45deg;height:50px;width:50px;background:red'><div style='rotate:45deg;height:20px;width:20px;background:lime'></div></div>\
         <div id=o style='position:absolute;left:0;top:0;width:60px;height:60px;background:rgb(1,2,3)'></div>",
    );
    assert_eq!(w.scene.groups.len(), 1);
    assert_eq!(w.scene.groups[0].scene.groups.len(), 1);
    let layers = w.scene.layers();
    let turned = layers.iter().position(|l| l.images.iter().any(|(_, d)| d.turn.is_some())).unwrap();
    let over = layers.iter().position(|l| l.under.iter().any(|q| q.covers().is_some_and(|r| (r.w, r.h) == (60.0, 60.0)))).unwrap();
    let mark = layers[turned].images.iter().find(|(_, d)| d.turn.is_some()).unwrap().0;
    let at = layers[over].under.iter().position(|q| q.covers().is_some_and(|r| (r.w, r.h) == (60.0, 60.0))).unwrap();
    assert!(over > turned || over == turned && at >= mark, "{over} {at} over {turned} {mark}");
    let o = w.id("o");
    w.point(25.0, 25.0);
    w.frame();
    assert!(w.frame().contains(&PageEvent::Hover(Some(o))));
}

/// What spins needs no layout, and its picture isn't painted again.
#[test]
fn turning_costs_no_layout() {
    let mut w = Window::new(
        "<style>@keyframes s { to { transform: rotate(360deg) } }</style>\
         <div style='margin:100px;height:40px;width:40px;background:red;animation:s 10s linear infinite'></div>",
    );
    let page = w.shell.page_of(w.tab).unwrap().1.clone();
    let mut t = oxide_css::animate::Timeline::default();
    let now = oxide_css::animate::clock();
    t.restyled(now, oxide_css::animate::Restyled { old: None, new: &page.styles, doc: &page.document, seen: &[], scripts: None });
    let page = Arc::new(oxide_core::page::Page { animations: t.animations().clone(), ..(*page).clone() });
    let nav = w.shell.browser.tab(w.tab).unwrap().nav;
    w.shell.browser.apply_load_event(LoadEvent::Updated { tab: w.tab, nav, page });
    w.frame();
    let list = w.shell.layouts[&w.tab].list.clone();
    let shown = |w: &Window| w.scene.layers().iter().flat_map(|l| &l.images).find_map(|(_, d)| Some((d.id, d.turn?.m[1]))).unwrap();
    let before = shown(&w);
    // (As little as it is, and it never ends: 60 frames a second are enough.)
    let next = w.wake.expect("another frame is due");
    assert!(!w.animates && next <= Instant::now() + std::time::Duration::from_millis(17));
    std::thread::sleep(std::time::Duration::from_millis(200));
    w.frame();
    let after = shown(&w);
    assert!(after.0 == before.0 && after.1 > before.1 + 0.05, "{before:?} {after:?}");
    assert!(Arc::ptr_eq(&list, &w.shell.layouts[&w.tab].list), "no layout was needed");
}
