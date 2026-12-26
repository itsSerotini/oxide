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
    /// What is missing of a known address after what was typed: shown as if it were typed and
    /// selected, and where it leads.
    pub completion: Option<Completion>,
    /// What an input method is composing, and where its window belongs.
    pub preedit: String,
    pub caret: std::cell::Cell<oxide_gfx::Rect>,
    /// The user has just taken something away: it isn't put back.
    shortened: bool,
    /// The settings it was made with.
    settings: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Completion {
    pub rest: String,
    pub url: String,
}

/// How much a known address counts: often visited ones do more, those visited lately too.
fn weight(visits: u32, last: i64, now: i64) -> f32 {
    let days = (now - last).max(0) / 86_400_000;
    let fresh = match days {
        0..4 => 1.0,
        4..14 => 0.7,
        14..31 => 0.5,
        31..90 => 0.3,
        _ => 0.1,
    };
    visits as f32 * fresh
}

fn now_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64)
}

/// An address without what nobody types: `https://` and `www.`. `None`: it isn't of the web,
/// or has a name and password in it.
fn bare(url: &str) -> Option<(&str, &str)> {
    let (scheme, rest) = url.split_once("://").filter(|(s, _)| matches!(*s, "http" | "https"))?;
    let host = rest.split(['/', '?', '#']).next()?;
    (!host.contains('@') && !host.is_empty()).then(|| (scheme, rest.strip_prefix("www.").unwrap_or(rest)))
}

/// The known address that `typed` is the start of: a site, or once its name is there, one of
/// its pages. Of several, the one that counts most.
fn complete(typed: &str, browser: &Browser) -> Option<Completion> {
    const LONGEST: usize = 200;
    let schemes = ["https", "http"];
    let after = schemes.iter().find_map(|s| {
        let (scheme, rest) = typed.split_once("://")?;
        scheme.eq_ignore_ascii_case(s).then_some((*s, rest))
    });
    let q = after.map_or(typed, |a| a.1);
    // (What is typed of these is meant: what is shown is what opens.)
    let www = after.is_some() || q.get(..4).is_some_and(|w| w.eq_ignore_ascii_case("www."));
    if q.is_empty() || q.contains(char::is_whitespace) {
        return None;
    }
    let now = now_ms();
    let visited = browser.history.iter().map(|h| (h.url.as_str(), weight(h.visits, h.last, now), h.visits > 1));
    let marked = browser.bookmarks.links().map(|(u, _)| (u, 2.0, true));
    let host_end = q.find(['/', '?', '#']);
    // Of each site, or address: how much it counts together, and the best way to write it.
    let mut sums: std::collections::HashMap<&str, (f32, f32, &str)> = Default::default();
    for (url, counts, often) in visited.chain(marked) {
        let Some((scheme, rest)) = bare(url).filter(|(s, _)| after.is_none_or(|a| a.0 == *s)) else { continue };
        let rest = if www { &url[scheme.len() + 3..] } else { rest };
        let known = match host_end {
            None => &rest[..rest.find(['/', '?', '#']).unwrap_or(rest.len())],
            // (A page the user was at once may be one that never comes again.)
            Some(_) if !often || rest.len() > q.len() + LONGEST => continue,
            Some(_) => rest,
        };
        let split = host_end.unwrap_or(q.len());
        let starts = known.get(..split).is_some_and(|k| k.eq_ignore_ascii_case(&q[..split])) && known[split..].starts_with(&q[split..]);
        if !starts {
            continue;
        }
        let e = sums.entry(known).or_insert((0.0, -1.0, url));
        e.0 += counts;
        if counts > e.1 {
            (e.1, e.2) = (counts, url);
        }
    }
    // What is there whole needs nothing more.
    if sums.contains_key(q) || sums.keys().any(|k| k.eq_ignore_ascii_case(q)) {
        return None;
    }
    let (known, (_, _, url)) =
        sums.into_iter().max_by(|a, b| a.1.0.total_cmp(&b.1.0).then_with(|| (b.0.len(), b.0).cmp(&(a.0.len(), a.0))))?;
    let url = match host_end {
        Some(_) => url.to_string(),
        None => {
            url[..url.find("://")? + 3 + url.split_once("://")?.1.find(['/', '?', '#']).unwrap_or(url.len() - url.find("://")? - 3)]
                .to_string()
                + "/"
        }
    };
    Some(Completion { rest: known[q.len()..].to_string(), url })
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
            completion: None,
            preedit: String::new(),
            caret: Default::default(),
            shortened: false,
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
        (self.completion, self.shortened) = (None, false);
        self.selected = 0;
        self.scroll = 0;
        self.opened_at = now;
        self.dirty = true;
    }

    pub fn hide(&mut self) {
        self.open = false;
        self.preedit.clear();
    }

    pub fn insert(&mut self, s: &str) {
        if self.selected_all {
            self.query.clear();
            self.selected_all = false;
        }
        self.query.push_str(s);
        self.shortened = false;
        self.reset_selection();
    }

    /// Takes over what completes the address, as if it had been typed. False if nothing does.
    pub fn accept(&mut self) -> bool {
        let Some(c) = self.completion.take().filter(|_| self.selected == 0) else { return false };
        self.query.push_str(&c.rest);
        self.shortened = false;
        self.reset_selection();
        true
    }

    pub fn backspace(&mut self, word: bool) {
        self.shortened = true;
        if self.selected_all {
            self.query.clear();
            (self.selected_all, self.completion) = (false, None);
        } else if self.completion.take().is_some() && self.selected == 0 {
            // What was only proposed goes first.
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
        // All that is seen, with what completes it.
        self.accept();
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
        self.completion = None;
        if !self.shortened && !q.is_empty() && self.query == q && settings.bool("search.complete") {
            self.completion = complete(q, browser);
        }

        if let Some(c) = &self.completion {
            self.items.push(Item {
                icon: Icon::Globe,
                title: format!("Open {q}{}", c.rest),
                detail: oxide_core::shown_url(&c.url).into_owned(),
                detail_is_url: true,
                kind: "Go",
                action: PaletteAction::Open(c.url.clone()),
                score: i32::MAX,
            });
        }
        // What is in the field is what Enter opens, also when it is all selected.
        let whole = self.query.trim();
        if !whole.is_empty() {
            let typed = engines::typed(settings, whole);
            let url = typed.url();
            let (is_search, title, detail) = match &typed {
                Typed::Go(url) => (false, format!("Open {whole}"), oxide_core::shown_url(url).into_owned()),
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
        // Often visited ones come before others that fit as well.
        let now = now_ms();
        let often = |w: f32| (w.ln_1p() * 5.0).min(24.0) as i32;
        let visits: std::collections::HashMap<&str, f32> =
            browser.history.iter().map(|h| (h.url.as_str(), weight(h.visits, h.last, now))).collect();
        // (There may be very many: only those that can be shown are made into items.)
        let mut known: Vec<(i32, &str, &str, bool)> = Vec::new();
        let mut place = |url, title, bias: i32, marked: bool| {
            let (a, b) = (fuzzy::score(q, title), fuzzy::score(q, url).map(|s| s - 12));
            if let Some(s) = a.into_iter().chain(b).max() {
                known.push((s + bias, url, title, marked));
            }
        };
        let mut marked = std::collections::HashSet::new();
        for (url, m) in browser.bookmarks.links() {
            if marked.insert(url) {
                place(url, &m.title, 4 + often(visits.get(url).copied().unwrap_or(0.0)), true);
            }
        }
        for h in browser.history.iter().filter(|h| !marked.contains(h.url.as_str())) {
            place(&h.url, &h.title, often(weight(h.visits, h.last, now)), false);
        }
        known.sort_by_key(|k| std::cmp::Reverse(k.0));
        for (score, url, title, marked) in known.into_iter().take(100) {
            self.items.push(Item {
                icon: if marked { Icon::Bookmark } else { Icon::History },
                title: title.to_string(),
                detail: oxide_core::shown_url(url).into_owned(),
                detail_is_url: true,
                kind: if marked { "Bookmark" } else { "History" },
                action: PaletteAction::Open(url.to_string()),
                score,
            });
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

    fn been(b: &mut Browser, url: &str, visits: u32, days_ago: i64) {
        let last = now_ms() - days_ago * 86_400_000;
        b.history.push(oxide_core::HistoryEntry { url: url.into(), title: url.into(), visits, last });
    }

    fn typed(b: &Browser, text: &str) -> Palette {
        let mut p = Palette::default();
        p.show(None, Target::CurrentTab, Instant::now());
        for c in text.chars() {
            p.insert(&c.to_string());
        }
        p.refresh(b, &Settings::default());
        p
    }

    #[test]
    fn known_addresses_are_finished() {
        let mut b = Browser::with_demo_session();
        b.history.clear();
        been(&mut b, "https://www.example.org/docs/Intro", 3, 0);
        been(&mut b, "https://exam.test/", 5, 200);
        been(&mut b, "http://plain.test:8080/a?b", 1, 0);
        been(&mut b, "https://user:pw@secret.test/", 9, 0);
        let of = |t: &str| typed(&b, t).completion.map(|c| (c.rest, c.url));
        let is = |rest: &str, url: &str| Some((rest.to_string(), url.to_string()));
        assert_eq!(of("ex"), is("ample.org", "https://www.example.org/"), "what was visited lately counts more");
        assert_eq!(of("EXAM."), is("test", "https://exam.test/"));
        assert_eq!(of("https://www.exampl"), is("e.org", "https://www.example.org/"));
        assert_eq!((of("http://www.exampl"), of("https://plain"), of("www.exam.t")), (None, None, None), "it says what it opens");
        assert_eq!((of("https://exampl"), of("éééé"), of("aééé"), of("https:é/")), (None, None, None, None));
        assert_eq!(of("example.org/d"), is("ocs/Intro", "https://www.example.org/docs/Intro"));
        assert_eq!(of("example.org/D"), None, "capitals matter in a path");
        assert_eq!(of("plain"), is(".test:8080", "http://plain.test:8080/"));
        for none in ["example.org", "example.org ", "ex am", "sec", "plain.test:8080/", "é", "https://", ""] {
            assert_eq!(of(none), None, "{none}");
        }
        // A bookmark is known as well.
        assert_eq!(of("wpt"), is(".fyi", "https://wpt.fyi/"));
        // It is what Enter opens, and what was typed comes next.
        let p = typed(&b, "ex");
        assert_eq!(p.selected_action(), Some(PaletteAction::Open("https://www.example.org/".into())));
        assert_eq!(p.items[1].kind, "Search");
    }

    #[test]
    fn what_is_selected_is_what_enter_opens() {
        let mut b = Browser::with_demo_session();
        been(&mut b, "https://example.org/", 3, 0);
        let mut p = Palette::default();
        p.show(Some("https://a.test/x"), Target::CurrentTab, Instant::now());
        p.refresh(&b, &Settings::default());
        assert_eq!(p.selected_action(), Some(PaletteAction::Open("https://a.test/x".into())));
        assert!(p.items.iter().any(|i| i.kind == "Tab"), "the tabs are there as well");
        // All of it goes, with what completed it.
        let mut p = typed(&b, "exa");
        p.select_all();
        assert_eq!(p.query, "example.org");
        p.backspace(false);
        assert_eq!((p.query.as_str(), &p.completion, p.selected_all), ("", &None, false));
    }

    #[test]
    fn what_is_proposed_goes_with_one_key_or_stays_with_another() {
        let mut b = Browser::with_demo_session();
        been(&mut b, "https://example.org/", 3, 0);
        let mut p = typed(&b, "exa");
        p.backspace(false);
        p.refresh(&b, &Settings::default());
        assert_eq!((p.query.as_str(), &p.completion), ("exa", &None), "only what wasn't typed goes");
        p.backspace(false);
        p.refresh(&b, &Settings::default());
        assert_eq!((p.query.as_str(), &p.completion), ("ex", &None), "and it doesn't come back");
        p.insert("a");
        p.refresh(&b, &Settings::default());
        assert!(p.accept() && p.query == "example.org" && !p.accept());
        let mut s = Settings::default();
        s.set("search.complete", "0");
        let mut p = typed(&b, "exa");
        p.refresh(&b, &s);
        assert_eq!(p.completion, None);
    }

    #[test]
    fn often_visited_ones_come_first() {
        let mut b = Browser::with_demo_session();
        b.history.clear();
        been(&mut b, "https://news.test/once", 1, 0);
        been(&mut b, "https://news.test/daily", 40, 0);
        been(&mut b, "https://wpt.fyi", 2, 0);
        let p = typed(&b, "news");
        let known: Vec<_> = p.items.iter().filter(|i| i.kind == "History").map(|i| i.title.as_str()).collect();
        assert_eq!(known, ["https://news.test/daily", "https://news.test/once"]);
        let p = typed(&b, "wpt");
        assert_eq!(p.items.iter().filter(|i| i.detail == "https://wpt.fyi").count(), 1, "a bookmark isn't there twice");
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
