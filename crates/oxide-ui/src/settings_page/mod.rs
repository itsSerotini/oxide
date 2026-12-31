//! `oxide://settings`: the page where everything can be changed, with the mouse or the
//! keyboard alone. The window draws it itself, from the list of settings
//! ([`crate::settings::all`]); no web page can open it, and none is asked for any part of it.
//!
//! A change counts at once. One that `defs.rs` has a warning for is explained first, and waits for
//! a second yes ([`Ask`]).

mod parts;
mod rows;

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;

use oxide_core::TabId;
use oxide_core::default_browser::Standing;
use oxide_core::updates::{How, State};
use oxide_gfx::{Color, Rect};
use oxide_net::filter::Status;

use crate::commands::Command;
use crate::settings::file::{self, Import};
use crate::settings::keys::{self, Chord};
use crate::settings::look::{self, Look};
use crate::settings::{Def, Section, Settings, all};
use crate::shell::{Action, Shell};
use crate::text_field::{Options, text_field};
use crate::tokens::{Palette, ThemeMode};
use crate::ui::{Align, Id, Ui, id};

/// What a file is of.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum What {
    Settings,
    Theme,
}

/// What the page can't do by itself (`app.rs`). Without a path the user is asked for one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SettingsAction {
    PickFolder,
    Export(What, Option<PathBuf>),
    Import(What, Option<PathBuf>),
    /// Deletes all that this site keeps.
    ClearSite(String),
    /// Looks which browser links open in ([`SettingsPage::standing`]).
    LookDefault,
    /// Opens the system's page where the user chooses it.
    ChooseDefault,
}

/// A change that waits for a second yes.
#[derive(Debug, Clone, PartialEq)]
struct Ask {
    site: Option<String>,
    key: String,
    value: String,
    why: &'static str,
}

/// A colour being mixed: its setting, the value it is, and hue, saturation, lightness and
/// opacity (which the value alone doesn't always tell).
type Mixing = (String, String, [f32; 4]);

#[derive(Debug, Default)]
pub struct SettingsPage {
    pub section: Section,
    query: String,
    /// The addresses it was last drawn for, by tab.
    urls: HashMap<TabId, String>,
    /// The setting whose colour or font is being chosen.
    open: Option<String>,
    mixing: Option<Mixing>,
    font_page: usize,
    font_query: String,
    ask: Option<Ask>,
    /// What was typed and can't be a value.
    refused: Option<(String, String)>,
    /// The command that gets the next shortcut pressed.
    record: Option<Command>,
    clash: Option<(Command, Chord)>,
    /// The button of the window that is being moved: where it is, and its name.
    held: Option<(Option<&'static str>, &'static str)>,
    /// The site whose own settings are shown.
    site: Option<String>,
    new_site: String,
    /// The site whose data is to go, and the one whose data went last.
    wipe: String,
    wiped: Option<String>,
    theme_name: String,
    /// What the window looked like before a theme was put on.
    before: Option<Look>,
    previews: Vec<(Look, ThemeMode, Palette)>,
    paths: [String; 2],
    import: Option<Import>,
    /// The user wants to see passwords without proving who they are. (They have to, for this.)
    pub unproven: bool,
    note: Option<(What, String)>,
    reset_all: bool,
    /// What was typed in fields that count once the user leaves them, by setting.
    drafts: BTreeMap<String, String>,
    /// A slider that counts once it is let go.
    slide: Option<(String, f32)>,
    /// Where the wheel is for something on the page, not the page.
    wheel: Vec<Rect>,
    focus: Option<Id>,
    /// A "Go there" of the search: the title to scroll to, and in how many frames more.
    goal: Option<(&'static str, u8)>,
    /// The title looked for while this frame is drawn, and where it was: its height, and how
    /// many controls came before it.
    seek: Option<&'static str>,
    sought: Option<(f32, usize)>,
    drawn: bool,
    /// How it is with new versions was in view when the page was last drawn.
    told: bool,
    /// The page was just opened: the search field gets the keyboard.
    pub start: bool,
    /// Whether links of other programs open in Oxide, once that is known.
    pub standing: Option<Standing>,
    /// It is being looked up, or is as new as it need be.
    pub looked: bool,
    /// What new versions are said to be, in place of what is so: a build under test never looks.
    #[cfg(test)]
    shown: Option<(State, How)>,
    /// Why the system's page didn't open.
    pub unopened: Option<String>,
}

impl SettingsPage {
    /// Shows a part of the page.
    pub fn show(&mut self, section: Section) {
        *self = SettingsPage {
            section,
            drafts: std::mem::take(&mut self.drafts),
            urls: std::mem::take(&mut self.urls),
            paths: std::mem::take(&mut self.paths),
            standing: self.standing,
            looked: self.looked,
            ..Self::default()
        };
    }

    /// Shows what a search finds.
    pub fn find(&mut self, words: &str) {
        self.show(self.section);
        self.query = words.into();
    }

    /// The part an address names (`oxide://settings/look`).
    pub fn open_address(&mut self, url: &str) {
        let slug = url.strip_prefix("oxide://settings/").unwrap_or_default();
        if let Some(s) = Section::ALL.into_iter().find(|s| s.slug() == slug) {
            self.show(s);
        }
    }

    /// Whether what is on screen says how it is with new versions.
    pub(crate) fn says_versions(&self) -> bool {
        self.drawn && self.told
    }

    /// Whether the next keys are a shortcut to be.
    pub fn is_recording(&self) -> bool {
        self.record.is_some()
    }

    pub fn stop_recording(&mut self) {
        self.record = None;
    }

    /// A shortcut was pressed for the command that waits for one.
    pub fn pressed(&mut self, s: &mut Settings, chord: Chord) {
        let Some(c) = self.record.take() else { return };
        if keys::clashes(s, c, &chord).is_empty() {
            keys::give(s, c, &chord, false);
        } else {
            self.clash = Some((c, chord));
        }
    }

    /// Whether the wheel at `m` is for something on the page.
    pub fn takes_wheel(&self, m: oxide_gfx::Point) -> bool {
        self.wheel.iter().any(|r| r.contains(m))
    }

    /// The file of what is to be kept in one.
    pub fn content(&self, what: What, s: &Settings) -> String {
        match what {
            What::Settings => file::export(s),
            What::Theme => {
                file::export_theme(&look::current(s, if self.theme_name.trim().is_empty() { "My theme" } else { &self.theme_name }))
            }
        }
    }

    pub fn say(&mut self, what: What, note: impl Into<String>) {
        self.note = Some((what, note.into()));
    }

    /// The text of a file the user wants to use. Settings are shown before they count.
    pub fn read(&mut self, what: What, text: &str, s: &mut Settings) {
        self.note = None;
        let left_out = |n: usize| match n {
            0 => String::new(),
            1 => " One entry was left out: this Oxide doesn't have it, or it can't be so.".into(),
            n => format!(" {n} entries were left out: this Oxide doesn't have them, or they can't be so."),
        };
        match what {
            What::Settings => match file::read(text, s) {
                Ok(i) => self.import = Some(i),
                Err(e) => self.say(what, e),
            },
            What::Theme => match file::read_theme(text) {
                Ok((t, ignored)) => {
                    let name = t.name.clone();
                    self.before = Some(look::current(s, "before"));
                    look::wear(s, &t);
                    let kept = if look::save(s, t) { "saved, and on now" } else { "on now. There is no room to save it" };
                    self.say(what, format!("“{name}” is {kept}.{}", left_out(ignored)));
                }
                Err(e) => self.say(what, e),
            },
        }
    }

    /// The folder the user chose in the system's window.
    pub fn folder(&mut self, s: &mut Settings, path: &std::path::Path) {
        self.drafts.remove("downloads.folder");
        self.put(s, "downloads.folder", &path.to_string_lossy());
    }

    /// Sets it, or asks first if that gives something up.
    fn put(&mut self, s: &mut Settings, key: &str, value: &str) {
        self.refused = None;
        let Some(d) = crate::settings::find(key) else { return };
        let Some(v) = d.kind.clean(value) else {
            self.refused = Some((key.into(), value.into()));
            return;
        };
        match (d.warn)(&v).filter(|_| v != s.get(key)) {
            Some(why) => self.ask = Some(Ask { site: None, key: key.into(), value: v, why }),
            None => {
                self.ask = None;
                s.set(key, &v);
            }
        }
    }

    fn keep_drafts(&mut self, s: &mut Settings) {
        for (key, text) in std::mem::take(&mut self.drafts) {
            self.put(s, &key, &text);
        }
    }

    /// After each frame: what was typed counts if the page isn't on screen any more.
    pub fn end_frame(&mut self, s: &mut Settings) {
        if !std::mem::take(&mut self.drawn) {
            self.keep_drafts(s);
            (self.record, self.slide) = (None, None);
            self.wheel.clear();
        }
    }
}

/// The page as it is being drawn: a column that grows downwards.
struct Page<'a, 'u> {
    ui: &'a mut Ui<'u>,
    s: &'a mut Settings,
    st: &'a mut SettingsPage,
    actions: &'a mut Vec<Action>,
    lists: Option<Status>,
    /// How it is with new versions. `None`: this window doesn't look.
    versions: Option<(State, How)>,
    /// The user asked for one.
    asked: bool,
    /// Where the page is seen.
    frame: Rect,
    tip: &'a mut Option<(String, Option<Command>, Rect)>,
    x: f32,
    y: f32,
    w: f32,
    bg: Color,
}

/// What can be found by a search and is no setting.
/// Each with the title of the heading or row of its part that it leads to.
const PLACES: &[(&str, &str, Section, &str)] = &[
    ("Export and import all settings", "export import backup file copy move transfer save load", Section::Data, "One file with everything"),
    ("Reset everything", "reset defaults restore factory", Section::Data, "Reset"),
    (
        "Sites with settings of their own",
        "site exceptions permissions per site allow block",
        Section::Privacy,
        "Sites with settings of their own",
    ),
    ("Default browser", "default browser links open other programs system windows choose", Section::General, "Default browser"),
    ("Clear browsing data", "clear delete history cookies cache", Section::Privacy, "Clear browsing data now"),
    ("Delete what one site keeps", "clear delete site data cookies storage databases", Section::Privacy, "Delete what one site keeps"),
    ("All your passwords", "password find show edit import export csv main master login", Section::Passwords, "All your passwords"),
    ("Check for updates", "update upgrade new newer version latest release look", Section::Info, "Version"),
    ("Installed version", "info about oxide number", Section::Info, "Version"),
    ("Oxide's website", "info about web page address homepage", Section::Info, "Website"),
];

/// Settings a search shows at most.
const MAX_FOUND: usize = 40;

/// Draws the page in `frame`, `scroll` far down. Returns how long it is.
pub fn draw(ui: &mut Ui, shell: &mut Shell, (tab, url): (TabId, &str), frame: Rect, scroll: f32, actions: &mut Vec<Action>) -> f32 {
    let tk = ui.theme.tokens;
    let p = *ui.theme.p();
    let find = shell.takes_search(tab);
    let mut st = std::mem::take(&mut shell.settings_page);
    if st.urls.get(&tab).is_none_or(|u| u != url) {
        st.urls.insert(tab, url.into());
        st.open_address(url);
    }
    st.urls.retain(|t, _| shell.browser.tab_any(*t).is_some());
    (st.drawn, st.told) = (true, false);
    st.wheel.clear();
    (st.seek, st.sought) = (st.goal.map(|g| g.0), None);
    let (revision, before) = (shell.settings.revision(), (st.section, st.query.clone()));

    let wide = frame.w >= 720.0 && frame.h >= 440.0;
    let nav_w = 208.0;
    let (gap, margin) = (tk.space.s8, if wide { tk.space.s6 } else { tk.space.s4 });
    let room = frame.w - 2.0 * margin - if wide { nav_w + gap } else { 0.0 };
    // (Narrower than this it is cut off.)
    let w = room.clamp(200.0, 720.0).floor();
    let left = (frame.x + margin + ((room - w) * 0.5).max(0.0)).round();
    let top = frame.y + tk.space.s8 - scroll;

    let lists = shell.shield.filters.as_ref().map(|f| f.status());
    let versions = shell.update.updates.as_ref().map(|u| (u.state(), u.wishes().how));
    #[cfg(test)]
    let versions = st.shown.clone().or(versions);
    let asked = shell.update.asked;
    let (nav_x, nav_y, x) = (left, if wide { frame.y + tk.space.s8 } else { top }, if wide { left + nav_w + gap } else { left });
    let mut page = Page {
        ui,
        s: &mut shell.settings,
        st: &mut st,
        actions,
        lists,
        versions,
        asked,
        frame,
        tip: &mut shell.tip,
        x,
        y: top,
        w,
        bg: p.bg_canvas,
    };

    let search = Rect::new(nav_x, nav_y, if wide { nav_w } else { w }, tk.size.omnibox);
    let q = page.st.query.clone();
    if std::mem::take(&mut page.st.start) || find {
        (page.ui.state.focus, page.ui.state.focus_visible) = (Some(id("settings.search")), false);
    }
    let out = text_field(page.ui, id("settings.search"), search, &q, Options { hint: "Search settings", ..Options::default() });
    if let Some(t) = out.changed {
        page.st.query = t;
    }
    if out.cancelled {
        page.st.query.clear();
    }
    let below = page.sections(nav_x, search.bottom() + tk.space.s3, if wide { None } else { Some(w) });
    if !wide {
        page.y = below + tk.space.s6;
    }
    if shell.private {
        page.notice("private", "This is a private window: what you change here counts in it, until you close it.", false, &[]);
    }
    match page.st.query.trim().to_lowercase() {
        q if q.is_empty() => page.section(),
        q => page.found(&q),
    }
    let end = page.y + tk.space.s12;

    // What the keyboard is at is in view.
    let focus = ui.state.focus.filter(|_| ui.state.focus_visible);
    if let (Some(r), true) = (ui.state.focus_rect, focus.is_some() && focus != st.focus) {
        let (over, under) = (frame.y + tk.space.s12 - r.y, r.bottom() + tk.space.s12 - frame.bottom());
        let fixed = wide && r.x < x;
        let by = if over > 0.0 { -over } else { under.max(0.0) };
        if by != 0.0 && !fixed {
            let to = (scroll + by).clamp(0.0, (end - top + tk.space.s8 - frame.h).max(0.0));
            shell.page_scroll.insert(tab, to);
            ui.wants_redraw = true;
        }
    }
    st.focus = focus;
    if before != (st.section, st.query.clone()) {
        st.keep_drafts(&mut shell.settings);
        shell.page_scroll.insert(tab, 0.0);
        shell.scroll_jumps.insert(tab);
        ui.wants_redraw = true;
    }
    // "Go there": to the setting, and the keyboard to its control. Twice, since the page can
    // only be scrolled as far as the frame before was long. Then never again, found or not.
    if st.seek.take().is_some()
        && let Some((title, left_frames)) = st.goal.take()
    {
        if let Some((y, controls)) = st.sought.take() {
            let to = (scroll + y - (frame.y + tk.space.s12)).clamp(0.0, (end - top + tk.space.s8 - frame.h).max(0.0));
            shell.page_scroll.insert(tab, to);
            shell.scroll_jumps.insert(tab);
            if let Some(control) = ui.focusable(controls) {
                (ui.state.focus, ui.state.focus_visible) = (Some(control), true);
                st.focus = Some(control);
            }
        }
        st.goal = (left_frames > 1).then_some((title, left_frames - 1));
        ui.wants_redraw = true;
    }
    ui.wants_redraw |= shell.settings.revision() != revision;
    shell.settings_page = st;
    end - top + tk.space.s8
}

impl Page<'_, '_> {
    /// The parts of the page to choose from: a list, or rows as wide as `wrap`. Returns
    /// where it ends.
    fn sections(&mut self, x: f32, y: f32, wrap: Option<f32>) -> f32 {
        let tk = self.ui.theme.tokens;
        let p = *self.ui.theme.p();
        let style = tk.type_.title;
        let (mut cx, mut cy) = (x, y);
        let h = tk.size.tab;
        for s in Section::ALL {
            let on = s == self.st.section && self.st.query.trim().is_empty();
            let w = match wrap {
                None => 208.0,
                Some(_) => (self.ui.measure(&style, s.title()).width + tk.space.s6).ceil(),
            };
            if wrap.is_some_and(|all| cx + w > x + all && cx > x) {
                (cx, cy) = (x, cy + h + tk.space.s1);
            }
            let r = Rect::new(cx, cy, w, h);
            let resp = self.ui.interact(id(("settings.section", s)), r, true);
            let fill = if on { p.bg_elevated } else { self.bg.mix(p.bg_hover, resp.hover_t) };
            if on || wrap.is_some() {
                self.ui.panel(r, fill, tk.radius.md, if on { p.border_strong } else { p.border });
            } else {
                self.ui.fill(r, p.bg_hover.fade(resp.hover_t), tk.radius.md);
            }
            let color = if on { p.text_primary } else { p.text_secondary };
            if wrap.is_none() {
                let ir = Rect::new(r.x + tk.space.s2, r.y, tk.icon.size, r.h);
                self.ui.icon(s.icon(), ir, color, 1.0, fill);
                let lx = ir.right() + tk.space.s2;
                self.ui.label(&style, s.title(), Rect::new(lx, r.y, r.right() - lx - tk.space.s2, r.h), color, Align::Start, Some(fill));
                cy += h + tk.space.s1;
            } else {
                self.ui.label(&style, s.title(), r, color, Align::Center, None);
                cx += w + tk.space.s1;
            }
            if resp.focused {
                self.ui.focus_ring(r, tk.radius.md);
            }
            if resp.clicked {
                self.st.show(s);
                self.st.drawn = true;
            }
        }
        if wrap.is_some() { cy + h } else { cy }
    }

    /// The chosen part.
    fn section(&mut self) {
        let section = self.st.section;
        let display = self.ui.theme.tokens.type_.display;
        self.text(&display, section.title(), self.ui.theme.p().text_primary);
        let defs: Vec<&'static Def> = all().iter().filter(|d| d.section == section).collect();
        let mut groups: Vec<&str> = Vec::new();
        for d in &defs {
            if !groups.contains(&d.group) {
                groups.push(d.group);
            }
        }
        if section == Section::General {
            self.default_browser();
        }
        for g in groups {
            self.heading(g);
            for d in defs.iter().filter(|d| d.group == g) {
                self.setting(d);
            }
        }
        match section {
            Section::Privacy => self.sites(),
            Section::Passwords => self.passwords(),
            Section::Blocker => self.lists_status(),
            Section::Data => self.data(),
            Section::Info => self.info(),
            _ => {}
        }
    }

    /// What a search finds.
    fn found(&mut self, query: &str) {
        let words: Vec<String> = query.split_whitespace().map(str::to_string).collect();
        let mut found: Vec<(u32, &'static Def)> = all().iter().filter_map(|d| Some((d.found_by(&words)?, d))).collect();
        found.sort_by_key(|(score, _)| std::cmp::Reverse(*score));
        let places: Vec<_> =
            PLACES.iter().filter(|(t, more, ..)| words.iter().all(|w| t.to_lowercase().contains(w) || more.contains(w.as_str()))).collect();
        let n = found.len() + places.len();
        let title = match n {
            0 => "Nothing found".into(),
            1 => "1 setting found".into(),
            n => format!("{n} settings found"),
        };
        let heading = self.ui.theme.tokens.type_.heading;
        self.text(&heading, &title, self.ui.theme.p().text_primary);
        if n == 0 {
            self.hint("Try another word, or look through the parts of the list.");
        }
        for (title, _, section, goal) in places {
            let w = crate::widgets::button_width(self.ui, "Go there");
            let r = self.row(title, section.title(), (w, self.ui.theme.tokens.space.s8), None);
            if crate::widgets::button(self.ui, id(("settings.place", title)), r, "Go there", false, true) {
                self.st.show(*section);
                self.st.goal = Some((goal, 2));
                self.st.drawn = true;
            }
        }
        let mut last = None;
        for (_, d) in found.iter().take(MAX_FOUND) {
            let group = format!("{} · {}", d.section.title(), d.group);
            if last.as_ref() != Some(&group) {
                self.heading(&group);
                last = Some(group);
            }
            self.setting(d);
        }
        if found.len() > MAX_FOUND {
            self.hint(&format!("And {} more: another word narrows it down.", found.len() - MAX_FOUND));
        }
    }
}

#[cfg(test)]
mod tests;
