//! The buttons of the window, which the user can have where they want: in the top bar,
//! beside the address, or at the foot of the sidebar.

use oxide_gfx::{Color, Rect};

use crate::commands::Command;
use crate::icons::Icon;
use crate::settings::Settings;
use crate::shell::{Action, Shell};
use crate::tokens::ThemeMode;
use crate::ui::{Ui, id};

/// Where buttons can be: the setting, and what the place is called.
pub const PLACES: &[(&str, &str)] =
    &[("layout.nav", "Beside the address"), ("layout.top", "Top bar"), ("layout.foot", "Foot of the sidebar")];

struct Button {
    name: &'static str,
    title: &'static str,
    icon: Icon,
    command: Command,
}

const BUTTONS: &[Button] = &[
    Button { name: "sidebar", title: "Sidebar", icon: Icon::PanelLeft, command: Command::ToggleSidebar },
    Button { name: "back", title: "Back", icon: Icon::ArrowLeft, command: Command::Back },
    Button { name: "forward", title: "Forward", icon: Icon::ArrowRight, command: Command::Forward },
    Button { name: "reload", title: "Reload", icon: Icon::RotateCw, command: Command::Reload },
    Button { name: "home", title: "Home page", icon: Icon::Home, command: Command::Home },
    Button { name: "newtab", title: "New tab", icon: Icon::Plus, command: Command::NewTab },
    Button { name: "shield", title: "Ad blocker", icon: Icon::Shield, command: Command::AdBlocker },
    Button { name: "star", title: "Bookmark", icon: Icon::Star, command: Command::ToggleBookmark },
    Button { name: "bookmarks", title: "Bookmarks", icon: Icon::Bookmark, command: Command::Bookmarks },
    Button { name: "passwords", title: "Passwords", icon: Icon::Key, command: Command::Passwords },
    Button { name: "history", title: "History", icon: Icon::History, command: Command::History },
    Button { name: "settings", title: "Settings", icon: Icon::Settings, command: Command::Settings },
    Button { name: "split", title: "Split view", icon: Icon::Columns, command: Command::ToggleSplit },
    Button { name: "more", title: "Tabs and commands", icon: Icon::More, command: Command::Palette },
    Button { name: "downloads", title: "Downloads", icon: Icon::Download, command: Command::Downloads },
    Button { name: "palette", title: "Search field", icon: Icon::Command, command: Command::Palette },
    Button { name: "theme", title: "Light or dark", icon: Icon::Sun, command: Command::ToggleTheme },
    Button { name: "mute", title: "Sound of the tab", icon: Icon::Volume, command: Command::ToggleMute },
    Button { name: "zen", title: "Fullscreen", icon: Icon::Maximize, command: Command::ToggleZen },
    Button { name: "zoomin", title: "Zoom in", icon: Icon::Plus, command: Command::ZoomIn },
    Button { name: "zoomout", title: "Zoom out", icon: Icon::Minus, command: Command::ZoomOut },
    Button { name: "cleardata", title: "Clear browsing data", icon: Icon::Trash, command: Command::ClearBrowsingData },
    Button { name: "devtools", title: "DevTools", icon: Icon::Code, command: Command::ToggleDevTools },
];

pub fn button_names() -> &'static [&'static str] {
    static NAMES: std::sync::LazyLock<Vec<&'static str>> = std::sync::LazyLock::new(|| BUTTONS.iter().map(|b| b.name).collect());
    &NAMES
}

/// What a button is called, and its picture.
pub fn describe(name: &str) -> Option<(&'static str, Icon)> {
    BUTTONS.iter().find(|b| b.name == name).map(|b| (b.title, b.icon))
}

/// The buttons at a place, in order.
pub fn at(s: &Settings, place: &str) -> Vec<&'static str> {
    let names = s.get(place).split(' ');
    names.filter_map(|n| BUTTONS.iter().find(|b| b.name == n).map(|b| b.name)).collect()
}

/// Leaves out the buttons there is no room for, the one for the settings last of all.
pub fn fit(buttons: &mut Vec<&'static str>, room: usize) {
    let gear = buttons.iter().skip(room).find(|b| **b == "settings").copied();
    buttons.truncate(room);
    if let (Some(gear), Some(last)) = (gear, buttons.last_mut()) {
        *last = gear;
    }
}

/// Whether tabs are along the top.
pub fn tabs_on_top(s: &Settings) -> bool {
    s.get("layout.tabs") == "top"
}

/// Moves a button to place `to`, before the one that is `at` there now; `None`: away.
pub fn put(s: &mut Settings, name: &str, from: Option<&str>, to: Option<(&str, usize)>) {
    if let Some(from) = from {
        let rest: Vec<&str> = at(s, from).into_iter().filter(|n| *n != name).collect();
        s.set(from, &rest.join(" "));
    }
    if let Some((place, i)) = to {
        let mut all = at(s, place);
        all.retain(|n| *n != name);
        let Some((name, _)) = button_names().iter().map(|n| (*n, ())).find(|(n, ())| *n == name) else { return };
        all.insert(i.min(all.len()), name);
        s.set(place, &all.join(" "));
    }
}

/// Draws a button of the window and does what it is for.
pub fn draw(ui: &mut Ui, shell: &mut Shell, place: &str, name: &'static str, r: Rect, bg: Color, actions: &mut Vec<Action>) {
    let Some(b) = BUTTONS.iter().find(|b| b.name == name) else { return };
    let tk = ui.theme.tokens;
    let p = *ui.theme.p();
    let tab = shell.browser.active_tab();
    let (enabled, on) = match b.name {
        "back" => (tab.is_some_and(|t| t.can_go_back()), false),
        "forward" => (tab.is_some_and(|t| t.can_go_forward()), false),
        "reload" => (tab.is_some(), false),
        "star" => (tab.is_some(), shell.is_bookmarked()),
        "split" => (tab.is_some(), shell.browser.workspace().split.is_some()),
        "settings" => (true, tab.is_some_and(|t| t.url().starts_with("oxide://settings"))),
        "history" => (true, tab.is_some_and(|t| t.url() == "oxide://history")),
        "bookmarks" => (true, tab.is_some_and(|t| t.url() == "oxide://bookmarks")),
        "mute" => (tab.is_some(), tab.is_some_and(|t| t.muted)),
        "devtools" => (true, shell.devtools.open),
        "zoomin" | "zoomout" => (tab.is_some_and(|t| !t.is_internal()), false),
        "shield" => (shell.shield.filters.is_some(), shell.shield.open),
        _ => (true, false),
    };
    let icon = match b.name {
        "theme" if ui.theme.mode == ThemeMode::Light => Icon::Moon,
        "mute" if on => Icon::VolumeOff,
        _ => b.icon,
    };
    let bg = if on { p.bg_surface } else { bg };
    if on {
        ui.fill(r, bg, tk.radius.sm);
    }
    let key = id(("button", place, b.name));
    let resp = if b.name == "downloads" {
        crate::downloads::button(ui, &shell.downloads, key, r, bg)
    } else {
        ui.icon_button(key, icon, r, bg, enabled)
    };
    if resp.clicked {
        actions.push(Action::Run(b.command));
    }
    if resp.hovered || resp.focused {
        shell.tip = Some((b.title.into(), Some(b.command), r));
    }
    if b.name == "shield" {
        shell.shield_button = r;
        crate::shield::mark(ui, shell, r, bg);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn buttons_move_go_and_come_back() {
        let mut s = Settings::default();
        assert_eq!(at(&s, "layout.top"), ["shield", "star", "settings", "split", "more"]);
        put(&mut s, "star", Some("layout.top"), Some(("layout.top", 4)));
        assert_eq!(at(&s, "layout.top"), ["shield", "settings", "split", "more", "star"]);
        put(&mut s, "more", Some("layout.top"), None);
        put(&mut s, "home", None, Some(("layout.nav", 0)));
        put(&mut s, "theme", Some("layout.foot"), Some(("layout.top", 0)));
        assert_eq!(at(&s, "layout.top"), ["theme", "shield", "settings", "split", "star"]);
        assert_eq!(at(&s, "layout.nav")[0], "home");
        assert_eq!(at(&s, "layout.foot"), ["downloads", "palette"]);
        put(&mut s, "nonsense", None, Some(("layout.top", 0)));
        s.set("layout.foot", "");
        assert!(at(&s, "layout.foot").is_empty() && at(&s, "layout.top").len() == 5);
    }
}
