//! Command palette / floating omnibox model. Rendering lives in `chrome::palette`.

use std::time::Instant;

use oxide_core::{Browser, TabId};

use crate::commands::Command;
use crate::fuzzy;
use crate::icons::Icon;
use crate::settings::engines::{self, Typed};
use crate::settings::{Settings, keys};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    /// Navigate the active tab (Ctrl+L, clicking the address field).
    CurrentTab,
    /// Open results in a new tab (Ctrl+T, Ctrl+K).
    NewTab,
}

#[derive(Debug, Clone, PartialEq)]
pub enum PaletteAction {
    SwitchTab(TabId),
    Open(String),
    Run(Command),
    /// Show this setting.
    Setting(&'static str),
}

#[derive(Debug, Clone)]
pub struct Item {
    pub icon: Icon,
    pub title: String,
    pub detail: String,
    /// Detail is a URL (rendered in mono).
    pub detail_is_url: bool,
    pub kind: &'static str,
    pub action: PaletteAction,
    score: i32,
}

#[derive(Debug)]
pub struct Palette {
    pub open: bool,
    pub query: String,
    /// The prefilled query is selected; the first keystroke replaces it.
    pub selected_all: bool,
    pub selected: usize,
    pub target: Target,
    pub items: Vec<Item>,
    pub opened_at: Instant,
    /// First visible row.
    pub scroll: usize,
    dirty: bool,
    /// The settings it was made with.
    settings: u64,
}

impl Default for Palette {
    fn default() -> Self {
        Self {
            open: false,
            query: String::new(),
            selected_all: false,
            selected: 0,
            target: Target::NewTab,
            items: Vec::new(),
            opened_at: Instant::now(),
            scroll: 0,
            dirty: true,
            settings: 0,
        }
    }
}

const MAX_ITEMS: usize = 48;

impl Palette {
    pub fn show(&mut self, prefill: Option<&str>, target: Target, now: Instant) {
        self.open = true;
        self.target = target;
        self.query.clear();
        if let Some(p) = prefill {
            self.query.push_str(p);
        }
        self.selected_all = prefill.is_some();
        self.selected = 0;
        self.scroll = 0;
        self.opened_at = now;
        self.dirty = true;
    }

    pub fn hide(&mut self) {
        self.open = false;
    }

    pub fn insert(&mut self, s: &str) {
        if self.selected_all {
            self.query.clear();
            self.selected_all = false;
        }
        self.query.push_str(s);
        self.reset_selection();
    }

    pub fn backspace(&mut self, word: bool) {
        if self.selected_all {
            self.query.clear();
            self.selected_all = false;
        } else if word {
            let trimmed = self.query.trim_end().len();
            let cut = self.query[..trimmed].char_indices().rfind(|(_, c)| c.is_whitespace() || matches!(c, '/' | '.'));
            let cut = cut.map_or(0, |(i, c)| i + c.len_utf8());
            self.query.truncate(cut);
        } else {
            self.query.pop();
        }
        self.reset_selection();
    }

    pub fn select_all(&mut self) {
        self.selected_all = !self.query.is_empty();
    }

    fn reset_selection(&mut self) {
        self.selected = 0;
        self.scroll = 0;
        self.dirty = true;
    }

    pub fn move_selection(&mut self, delta: i32, visible_rows: usize) {
        if self.items.is_empty() {
            return;
        }
        let n = self.items.len() as i32;
        self.selected = (self.selected as i32 + delta).rem_euclid(n) as usize;
        if self.selected < self.scroll {
            self.scroll = self.selected;
        } else if self.selected >= self.scroll + visible_rows {
            self.scroll = self.selected + 1 - visible_rows;
        }
    }

    pub fn selected_action(&self) -> Option<PaletteAction> {
        self.items.get(self.selected).map(|i| i.action.clone())
    }

    pub fn invalidate(&mut self) {
        self.dirty = true;
    }

    /// Rebuilds the ranked result list if the query or the browser changed.
    pub fn refresh(&mut self, browser: &Browser, settings: &Settings) {
        if !std::mem::take(&mut self.dirty) && self.settings == settings.revision() {
            return;
        }
        self.settings = settings.revision();
        self.items.clear();
        let q = if self.selected_all { "" } else { self.query.trim() };

        if !q.is_empty() {
            let typed = engines::typed(settings, q);
            let url = typed.url();
            let (is_search, title, detail) = match &typed {
                Typed::Go(url) => (false, format!("Open {q}"), oxide_core::shown_url(url).into_owned()),
                Typed::Search { with, words } => (true, format!("Search for “{words}”"), with.name.clone()),
            };
            self.items.push(Item {
                icon: if is_search { Icon::Search } else { Icon::Globe },
                title,
                detail,
                detail_is_url: !is_search,
                kind: if is_search { "Search" } else { "Go" },
                action: PaletteAction::Open(url),
                score: i32::MAX,
            });
        }

        let push = |items: &mut Vec<Item>, item: Item, primary: &str, secondary: &str, bias: i32| {
            let s = fuzzy::score(q, primary).into_iter().chain(fuzzy::score(q, secondary).map(|s| s - 12)).max();
            if let Some(s) = s {
                items.push(Item { score: s + bias, ..item });
            }
        };

        let active = browser.workspace().active;
        for t in browser.essentials.iter().chain(browser.workspace().tabs.iter()) {
            if Some(t.id) == active && q.is_empty() {
                continue;
            }
            push(
                &mut self.items,
                Item {
                    icon: Icon::Layers,
                    title: t.title.clone(),
                    detail: oxide_core::shown_url(t.url()).into_owned(),
                    detail_is_url: true,
                    kind: "Tab",
                    action: PaletteAction::SwitchTab(t.id),
                    score: 0,
                },
                &t.title,
                t.url(),
                if q.is_empty() { 30 } else { 12 },
            );
        }
        for d in crate::settings::all().iter().filter(|d| !q.is_empty() && !d.key.starts_with("keys.")) {
            push(
                &mut self.items,
                Item {
                    icon: d.section.icon(),
                    title: d.title.clone(),
                    detail: format!("{} · {}", d.section.title(), d.group),
                    detail_is_url: false,
                    kind: "Setting",
                    action: PaletteAction::Setting(&d.key),
                    score: 0,
                },
                &d.title,
                d.words,
                0,
            );
        }
        let commands = Command::PALETTE.iter().copied().chain((0..browser.workspaces.len()).map(Command::SwitchWorkspace));
        for c in commands {
            let title = match c {
                Command::SwitchWorkspace(i) => format!("Switch to {}", browser.workspaces[i].name),
                _ => c.title(),
            };
            let detail = keys::shown(settings, c);
            let key = title.clone();
            push(
                &mut self.items,
                Item { icon: c.icon(), title, detail, detail_is_url: false, kind: "Command", action: PaletteAction::Run(c), score: 0 },
                &key,
                "",
                if q.is_empty() { 10 } else { 6 },
            );
        }
        for (list, kind, icon) in [(&browser.bookmarks, "Bookmark", Icon::Bookmark), (&browser.history, "History", Icon::History)] {
            for h in list.iter() {
                push(
                    &mut self.items,
                    Item {
                        icon,
                        title: h.title.clone(),
                        detail: oxide_core::shown_url(&h.url).into_owned(),
                        detail_is_url: true,
                        kind,
                        action: PaletteAction::Open(h.url.clone()),
                        score: 0,
                    },
                    &h.title,
                    &h.url,
                    0,
                );
            }
        }
        // Stable sort keeps category order for ties.
        self.items.sort_by_key(|i| std::cmp::Reverse(i.score));
        self.items.truncate(MAX_ITEMS);
        self.selected = self.selected.min(self.items.len().saturating_sub(1));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typing_ranks_matching_commands() {
        let b = Browser::with_demo_session();
        let mut p = Palette::default();
        p.show(None, Target::NewTab, Instant::now());
        p.insert("toggle side");
        p.refresh(&b, &Settings::default());
        // First row is always the raw "search for" entry; the command comes next.
        assert_eq!(p.items[0].kind, "Search");
        assert_eq!(p.items[1].action, PaletteAction::Run(Command::ToggleSidebar));
    }

    #[test]
    fn prefill_is_replaced_by_first_keystroke() {
        let mut p = Palette::default();
        p.show(Some("https://example.com"), Target::CurrentTab, Instant::now());
        p.insert("g");
        assert_eq!(p.query, "g");
    }

    #[test]
    fn word_backspace() {
        let mut p = Palette::default();
        p.show(None, Target::NewTab, Instant::now());
        p.insert("rust wgpu docs");
        p.backspace(true);
        assert_eq!(p.query, "rust wgpu ");
    }
}
