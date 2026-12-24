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
use crate::ui::{Input, Ui, UiState};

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
        let b = Browser::from_session(old.session(), Vec::new(), Vec::new());
        let mut shell = Shell::with_browser(ThemeMode::Dark, b);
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
