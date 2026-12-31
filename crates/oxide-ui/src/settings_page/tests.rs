use std::time::{Duration, Instant};

use oxide_core::Browser;
use oxide_gfx::{Point, Scene, TextSystem};

use super::*;
use crate::settings::{Kind, find};
use crate::ui::{EditKey, Input, UiState};

struct Bench {
    shell: Shell,
    scene: Scene,
    text: TextSystem,
    input: Input,
    state: UiState,
    size: (f32, f32),
    now: Instant,
}

impl Bench {
    fn new(section: Section) -> Self {
        let mut shell = Shell::with_browser(ThemeMode::Dark, Browser::with_demo_session());
        shell.settings.set("look.motion", "none");
        shell.settings.take_changes();
        shell.open_settings(section);
        let (scene, text) = (Scene::default(), TextSystem::new());
        let mut b =
            Bench { shell, scene, text, input: Input::default(), state: UiState::default(), size: (1200.0, 4000.0), now: Instant::now() };
        b.frame();
        b
    }

    fn frame(&mut self) -> Vec<Action> {
        let mut actions = Vec::new();
        self.now += Duration::from_millis(16);
        let theme = self.shell.theme();
        let mut ui = Ui::new(&mut self.scene, &mut self.text, theme, &self.input, &mut self.state, self.now);
        crate::chrome::build(&mut ui, &mut self.shell, self.size.0, self.size.1, &mut actions);
        ui.finish();
        self.shell.settings_page.end_frame(&mut self.shell.settings);
        self.input.end_frame();
        actions
    }

    /// Goes to a control as the Tab key would, and draws it.
    fn focus(&mut self, id: Id) {
        assert!(self.state.focus_order.contains(&id), "the keyboard gets there");
        (self.state.focus, self.state.focus_visible) = (Some(id), true);
        self.frame();
    }

    fn press(&mut self, id: Id) -> Vec<Action> {
        self.focus(id);
        self.input.activate = true;
        let mut out = self.frame();
        out.extend(self.frame());
        out
    }

    fn keys(&mut self, keys: impl IntoIterator<Item = EditKey>) {
        self.input.keys.extend(keys);
        self.frame();
    }

    fn write(&mut self, id: Id, text: &str) {
        self.focus(id);
        self.keys([EditKey::SelectAll, EditKey::Insert(text.into())]);
    }

    fn get(&self, key: &str) -> &str {
        self.shell.settings.get(key)
    }
}

#[test]
fn every_part_fits_every_window() {
    for section in Section::ALL {
        for (w, h) in [(1360.0, 860.0), (900.0, 620.0), (640.0, 420.0)] {
            for mode in ["dark", "light"] {
                let mut b = Bench::new(section);
                b.shell.settings.set("look.mode", mode);
                b.size = (w, h);
                b.frame();
                b.frame();
                let tab = b.shell.browser.active_tab().unwrap().id;
                assert!(b.shell.page_height[&tab] > 100.0, "{section:?}");
            }
        }
    }
}

/// Beside another page there may be hardly any room.
#[test]
fn a_sliver_of_a_window_does_no_harm() {
    for section in Section::ALL {
        for w in [30.0, 260.0, 300.0, 420.0] {
            let mut b = Bench::new(section);
            b.shell.settings.set("layout.side-open", "0");
            let text = r#"{"oxide":"settings","version":1,"values":{"privacy.https":"off"}}"#;
            b.shell.settings_page.read(What::Settings, text, &mut b.shell.settings);
            b.shell.settings_page.open = Some("look.font".into());
            b.size = (w, 420.0);
            b.frame();
            b.frame();
        }
    }
}

/// The control of every setting is where the Tab key goes.
#[test]
fn the_keyboard_reaches_every_setting() {
    for section in Section::ALL {
        let b = Bench::new(section);
        for d in all().iter().filter(|d| d.section == section) {
            let k = d.key.as_str();
            let want = match d.kind {
                _ if k == "search.engine" => id(("set", k, 0usize)),
                _ if k == "look.themes" => id(("settings.theme", 0usize)),
                _ if k == "blocker.lists" => id(("settings.list", &oxide_net::filter::list_names()[0])),
                Kind::Items(_) => {
                    let place = crate::layout::PLACES.iter().find(|p| p.0 == k).map(|p| p.0);
                    id(("settings.chip", place, crate::layout::at(&b.shell.settings, k)[0]))
                }
                Kind::Keys => id(("settings.key.add", &d.key)),
                Kind::Bool | Kind::Number { .. } => id(("set", k)),
                Kind::Choice(_) => {
                    let (beside, below) = (id((id(("set", k)), 0usize)), id(("set", k, 0usize)));
                    if b.state.focus_order.contains(&beside) { beside } else { below }
                }
                Kind::Color { .. } => id(("set.swatch", k)),
                Kind::Font => id(("set.font", k)),
                Kind::Text { .. } | Kind::Lines { .. } | Kind::Folder => id(("set.text", k)),
                Kind::Own(_) => continue,
            };
            assert!(b.state.focus_order.contains(&want), "{k} has no place for the keyboard");
        }
    }
}

#[test]
fn a_switch_works_with_mouse_and_keyboard() {
    let mut b = Bench::new(Section::Blocker);
    let key = id(("set", "blocker.on"));
    b.focus(key);
    let r = b.state.focus_rect.unwrap();
    b.press(key);
    assert_eq!(b.get("blocker.on"), "0");
    b.input.mouse = Some(Point::new(r.center().x, r.center().y));
    b.frame();
    (b.input.pressed, b.input.down) = (true, true);
    b.frame();
    (b.input.released, b.input.down) = (true, false);
    b.frame();
    assert_eq!(b.get("blocker.on"), "1");
}

#[test]
fn a_slider_moves_by_steps_and_a_field_takes_numbers() {
    let mut b = Bench::new(Section::Pages);
    b.focus(id(("set", "page.zoom")));
    assert!(b.state.arrows.is_some());
    b.keys([EditKey::Right { word: false, select: false }, EditKey::Right { word: false, select: false }]);
    assert_eq!(b.get("page.zoom"), "120");
    let field = id(("set.text", "page.zoom"));
    b.write(field, "85 %");
    b.keys([EditKey::Enter { ctrl: false }]);
    assert_eq!(b.get("page.zoom"), "85");
    b.write(field, "9000");
    b.keys([EditKey::Enter { ctrl: false }]);
    assert_eq!(b.get("page.zoom"), "85");
    assert!(b.shell.settings_page.refused.is_some(), "it says why");
}

#[test]
fn less_safety_takes_a_second_yes() {
    let mut b = Bench::new(Section::Privacy);
    let off = id((id(("set", "privacy.https")), 2usize));
    b.press(off);
    assert_eq!(b.get("privacy.https"), "only");
    b.press(id(("settings.answer", "privacy.https", 0usize)));
    assert!(b.shell.settings_page.ask.is_none() && b.get("privacy.https") == "only");
    b.press(off);
    b.press(id(("settings.answer", "privacy.https", 1usize)));
    assert_eq!(b.get("privacy.https"), "off");
    b.press(id(("settings.reset", "privacy.https")));
    assert_eq!(b.get("privacy.https"), "only");
}

#[test]
fn a_site_can_have_its_own() {
    let mut b = Bench::new(Section::Privacy);
    b.write(id("settings.site.new"), "https://www.example.com/x");
    b.keys([EditKey::Enter { ctrl: false }]);
    b.frame();
    // Cookies: after “As all” comes the first choice.
    let field = "example.com cookies";
    let (beside, below) = (id((id(("set", field)), 3usize)), id(("set", field, 3usize)));
    b.press(if b.state.focus_order.contains(&beside) { beside } else { below });
    assert_eq!(b.shell.settings.of_site("example.com", "cookies"), Some("none"));
    b.press(id(("settings.site.remove", "example.com")));
    assert_eq!(b.shell.settings.sites().count(), 0);
}

#[test]
fn what_one_site_keeps_can_be_deleted() {
    let mut b = Bench::new(Section::Privacy);
    let wipes = |actions: Vec<Action>| {
        let of = actions.into_iter().filter_map(|a| match a {
            Action::Settings(SettingsAction::ClearSite(s)) => Some(s),
            _ => None,
        });
        of.collect::<Vec<_>>()
    };
    b.write(id("settings.wipe.site"), "no site");
    assert!(!b.state.focus_order.contains(&id("settings.wipe")));
    b.shell.settings_page.wipe.clear();
    b.write(id("settings.wipe.site"), "https://www.example.com/x");
    assert_eq!(wipes(b.press(id("settings.wipe"))), ["example.com"]);
    b.frame();
    assert_eq!((b.shell.settings_page.wipe.as_str(), b.shell.settings_page.wiped.as_deref()), ("", Some("example.com")));
}

#[test]
fn what_was_typed_counts_when_the_page_goes() {
    let mut b = Bench::new(Section::Blocker);
    b.write(id(("set.text", "blocker.rules")), "||ads.test^\n! a comment");
    assert_eq!(b.get("blocker.rules"), "", "not while it is typed");
    b.shell.browser.open_tab("oxide://about");
    b.frame();
    assert_eq!(b.get("blocker.rules"), "||ads.test^");
}

#[test]
fn a_shortcut_that_is_taken_is_asked_about() {
    let mut b = Bench::new(Section::Shortcuts);
    let star = keys::setting(Command::ToggleBookmark);
    b.press(id(("settings.key.add", &star)));
    assert!(b.shell.settings_page.is_recording());
    let t = Chord::parse("Ctrl+T").unwrap();
    b.shell.settings_page.pressed(&mut b.shell.settings, t.clone());
    b.frame();
    assert_eq!(keys::command(&b.shell.settings, std::slice::from_ref(&t)), Some(Command::NewTab));
    b.press(id(("settings.answer", star.as_str(), 1usize)));
    assert_eq!(keys::command(&b.shell.settings, &[t]), Some(Command::ToggleBookmark));
}

#[test]
fn a_file_is_shown_before_it_counts() {
    let mut b = Bench::new(Section::Data);
    let text = r#"{"oxide":"settings","version":1,"values":{"look.corners":"0","privacy.https":"off"}}"#;
    b.shell.settings_page.read(What::Settings, text, &mut b.shell.settings);
    b.frame();
    assert_eq!(b.get("look.corners"), "100");
    b.press(id(("settings.answer", "import", 1usize)));
    assert_eq!((b.get("look.corners"), b.get("privacy.https")), ("0", "off"));
    b.press(id("settings.reset-all"));
    b.press(id(("settings.answer", "reset-all", 1usize)));
    assert!(b.shell.settings.changed().is_empty());
}

#[test]
fn themes_go_on_and_back() {
    let mut b = Bench::new(Section::Look);
    b.shell.settings.set("look.corners", "50");
    b.frame();
    b.press(id(("settings.theme", 1usize)));
    assert!(look::is_worn(&b.shell.settings, &look::presets()[1]));
    b.press(id(("settings.button", "theme.undo", 0usize)));
    assert_eq!(b.get("look.corners"), "50");
    b.write(id("settings.theme.name"), "Mine");
    b.keys([EditKey::Enter { ctrl: false }]);
    assert_eq!(look::saved(&b.shell.settings)[0].name, "Mine");
}

#[test]
fn a_button_is_moved_with_the_keyboard() {
    let mut b = Bench::new(Section::Layout);
    b.press(id(("settings.chip", Some("layout.top"), "star")));
    b.press(id(("settings.button", "layout.top", 2usize)));
    assert!(!crate::layout::at(&b.shell.settings, "layout.top").contains(&"star"));
    b.press(id(("settings.button", "away", 0usize)));
    assert!(crate::layout::at(&b.shell.settings, "layout.nav").contains(&"star"));
}

#[test]
fn a_search_shows_what_it_finds() {
    let mut b = Bench::new(Section::General);
    b.write(id("settings.search"), "zoom");
    b.frame();
    assert!(b.state.focus_order.contains(&id(("set", "page.zoom"))));
    b.shell.settings_page.find("Round corners");
    b.frame();
    assert!(b.state.focus_order.contains(&id(("set", "look.corners"))));
}

#[test]
fn an_address_names_a_part() {
    let mut page = SettingsPage::default();
    page.open_address("oxide://settings/privacy");
    assert_eq!(page.section, Section::Privacy);
    page.open_address("oxide://settings/nonsense");
    assert_eq!(page.section, Section::Privacy);
    assert!(find("page.zoom").is_some());
}

/// The page looks once, and has the system asked only when the user wants it.
#[test]
fn the_default_browser_is_the_users_choice() {
    let button = id("settings.default");
    let mut b = Bench::new(Section::Look);
    b.shell.settings_page.show(Section::General);
    let looks = |actions: Vec<Action>| actions.iter().filter(|a| matches!(a, Action::Settings(SettingsAction::LookDefault))).count();
    assert_eq!((looks(b.frame()), looks(b.frame())), (1, 0));
    for (standing, can) in [(Standing::Cannot("why"), false), (Standing::Other, true), (Standing::Chosen, true)] {
        b.shell.settings_page.standing = Some(standing);
        b.frame();
        b.frame();
        assert_eq!(b.state.focus_order.contains(&button), can, "{standing:?}");
    }
    assert!(b.press(button).contains(&Action::Settings(SettingsAction::ChooseDefault)));
    // Back from the system's page, it looks again.
    b.shell.settings_page.looked = false;
    assert_eq!(looks(b.frame()), 1);
    b.shell.settings_page.find("default browser");
    b.frame();
    assert!(b.state.focus_order.contains(&id(("settings.place", "Default browser"))));
}

#[test]
fn go_there_scrolls_to_what_it_names() {
    for (title, _, section, goal) in PLACES {
        let mut b = Bench::new(Section::General);
        b.size = (1200.0, 500.0);
        b.write(id("settings.search"), title);
        b.frame();
        b.press(id(("settings.place", title)));
        for _ in 0..3 {
            b.frame();
        }
        assert_eq!(b.shell.settings_page.section, *section, "{goal}");
        // The control after the title has the keyboard, so the title was found, and is in view.
        let at = b.state.focus_rect.unwrap_or_else(|| panic!("{goal} is nowhere to be seen"));
        assert!(at.y > 0.0 && at.bottom() < b.size.1, "{goal} is out of view: {at:?}");
        assert!(b.shell.settings_page.goal.is_none(), "it doesn't pull the page back");
    }
}

/// The website opens in a tab of its own, and the keyboard gets to it.
#[test]
fn the_website_is_a_link_to_a_new_tab() {
    let mut b = Bench::new(Section::Info);
    let go = Action::Go { url: "https://oxide.techtini.dev".into(), new_tab: true };
    assert!(b.press(id("settings.website")).contains(&go));
    b.shell.settings_page.open_address("oxide://settings/general");
    b.shell.settings_page.open_address("oxide://settings/info");
    assert_eq!(b.shell.settings_page.section, Section::Info);
}

/// Where Oxide doesn't look for new versions, there is nothing to press.
#[test]
fn a_build_that_does_not_look_is_not_told_to() {
    let button = id("settings.updates.check");
    let mut b = Bench::new(Section::Info);
    assert!(!b.state.focus_order.contains(&button), "a private window");
    b.shell.settings_page.shown = Some((State::Off("Only an installed Oxide looks for new versions."), How::Auto));
    b.frame();
    b.frame();
    assert!(!b.state.focus_order.contains(&button), "not installed");
}

/// The button asks, and what answers is shown with what can be done about it.
#[test]
fn a_look_for_new_versions_is_asked_for_and_answered() {
    let button = id("settings.updates.check");
    let mut b = Bench::new(Section::Info);
    b.shell.settings_page.shown = Some((State::Idle, How::Ask));
    b.frame();
    assert!(b.press(button).contains(&Action::Run(Command::CheckForUpdates)));
    let found = State::Found(oxide_setup::release::Version(9, 0, 0));
    b.shell.settings_page.shown = Some((found, How::Ask));
    b.frame();
    let get = Action::Update(crate::updates::UpdateAction::Get);
    assert!(b.press(id(("settings.button", "updates", 0usize))).contains(&get));
    b.shell.settings_page.find("check for updates");
    b.frame();
    assert!(b.state.focus_order.contains(&id(("settings.place", "Check for updates"))));
}

/// The bar doesn't say a second time what the page says, and says what the page doesn't.
#[test]
fn the_bar_is_quiet_where_the_page_answers() {
    let close = id(("update", 0usize));
    let mut b = Bench::new(Section::Info);
    b.shell.update.updates = Some(oxide_core::updates::Updates::new());
    b.shell.update.asked = true;
    b.shell.settings_page.shown = Some((State::Looking, How::Auto));
    b.frame();
    assert!(!b.state.focus_order.contains(&close));
    b.shell.update.problem = Some("Files are still downloading.".into());
    b.frame();
    assert!(b.state.focus_order.contains(&close));
    b.shell.update.problem = None;
    // Scrolled out of view, the page says nothing.
    b.size = (640.0, 300.0);
    b.frame();
    b.shell.update.asked = true;
    b.frame();
    assert!(b.state.focus_order.contains(&close), "out of view");
    b.size = (1200.0, 4000.0);
    b.frame();
    assert!(!b.state.focus_order.contains(&close));
    // What was read there isn't said again, and what is asked for after that is.
    b.shell.settings_page.show(Section::General);
    b.frame();
    assert!(!b.shell.update.asked && !b.state.focus_order.contains(&close), "read on the page");
    b.shell.update.asked = true;
    b.frame();
    assert!(b.state.focus_order.contains(&close), "elsewhere it speaks");
}
