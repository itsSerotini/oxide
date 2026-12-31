//! What a page may do only if the user says so: show notifications, and read what they
//! copied. The window asks, for the site it knows the page is of, and keeps the answer in the
//! settings of that site.
//!
//! - **Who is asked about** is the site of the page itself. A frame has a say only if it and
//!   all pages around it are of one origin; and nobody is asked for a page that came over a
//!   connection others can change.
//! - **When**: right after the user did something in that page, once while it is open. An
//!   answer is kept; closing the question isn't one.
//! - **What a page can't do** is lead a click onto the answer: the buttons take none in the
//!   moment after they appear ([`Shown`]).
//!
//! A link another program opens (`mailto:`, `tel:`) is asked about in the same way, every
//! time: after a click in the page or a frame of its origin, or when the user typed it.

use std::collections::HashSet;
use std::time::{Duration, Instant};

use oxide_core::TabId;
use oxide_core::script::{HostMsg, Permit, Power, SiteAsk, SiteSaid};
use oxide_gfx::{Quad, Rect};

use crate::clicks::Clicks;
use crate::icons::Icon;
use crate::shell::{Action, Shell};
use crate::ui::{Align, Ui, id};
use crate::widgets;

/// Since when something that asks can be seen: a click that was meant for the page below it
/// comes too soon to count.
#[derive(Debug, Clone, Copy, Default)]
pub struct Shown(Option<Instant>);

impl Shown {
    const SETTLES: Duration = Duration::from_millis(600);

    /// It is drawn now. Returns whether clicks count by now.
    pub fn draw(&mut self, now: Instant) -> bool {
        now.saturating_duration_since(*self.0.get_or_insert(now)) >= Self::SETTLES
    }

    /// The same without drawing it.
    pub fn is_ready(&self, now: Instant) -> bool {
        self.0.is_some_and(|t| now.saturating_duration_since(t) >= Self::SETTLES)
    }

    /// It can't be seen any more: the next time counts from the beginning.
    pub fn hide(&mut self) {
        self.0 = None;
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Said {
    Allow,
    Block,
    /// Closed: no answer.
    Nothing,
}

/// What the user says to the question with this number.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct QuestionAction(pub u64, pub Said);

#[derive(Debug, Clone)]
pub struct Question {
    number: u64,
    /// The tab, and the page it was.
    root: (TabId, u64),
    /// Who asks: the page, or a frame of its origin.
    from: (TabId, u64),
    pub what: What,
    /// Empty when the user themself typed or chose it.
    pub site: String,
    shown: Shown,
    place: Rect,
}

#[derive(Debug, Clone, PartialEq)]
pub enum What {
    /// The page's number for it, too.
    Power { power: Power, ask: SiteAsk },
    /// To open `url` with the program of this name, if there is one.
    Link { url: String, program: Option<String> },
}

#[derive(Debug, Default)]
pub struct Questions {
    open: Vec<Question>,
    /// What pages have asked for already.
    asked: HashSet<(TabId, u64, Power)>,
    next: u64,
}

/// What the window does for a page.
#[derive(Debug, PartialEq, Eq)]
pub enum Done {
    /// Tell the page.
    Say((TabId, u64), SiteSaid),
    /// Tell the page what is on the clipboard.
    Read((TabId, u64), u32),
    Write((TabId, u64), u32, String),
    Notify((TabId, u64), u32, oxide_core::script::Notice, String),
    CloseNotice((TabId, u64), u32),
    /// Somebody is asked.
    Asked,
    /// Have the other program open it.
    Open(String),
    Nothing,
}

impl Questions {
    pub fn of(&self, tab: TabId, nav: u64) -> Option<&Question> {
        self.open.iter().find(|q| q.root == (tab, nav))
    }

    /// The number of a page's question.
    #[cfg(test)]
    pub fn number(&self, tab: TabId, nav: u64) -> Option<u64> {
        self.of(tab, nav).map(|q| q.number)
    }

    /// Forgets pages that are gone. `there`: whether a tab or frame still has that page.
    pub fn retain(&mut self, there: impl Fn(TabId, u64) -> bool) {
        self.open.retain(|q| there(q.root.0, q.root.1) && there(q.from.0, q.from.1));
        self.asked.retain(|a| there(a.0, a.1));
    }
}

/// The setting of a site that has the answer.
fn key(power: Power) -> &'static str {
    match power {
        Power::Notifications => "notifications",
        Power::Clipboard => "clipboard",
    }
}

/// The tab that shows the page `(tab, nav)`, its navigation, and the site, if that page may
/// have the user asked for something.
pub fn asker(shell: &Shell, (tab, nav): (TabId, u64)) -> Option<((TabId, u64), String)> {
    let (_, page) = shell.page_of(tab).filter(|(n, _)| *n == nav)?;
    let url = page.principal.named_by().filter(|u| oxide_core::script::is_secure(u))?;
    // Every page on the way up is of the same origin.
    let mut at = (tab, nav);
    while let Some(f) = shell.frames.get(at.0) {
        at = (f.parent, f.parent_nav);
        let (_, around) = shell.page_of(at.0).filter(|(n, _)| *n == at.1)?;
        if !around.principal.same(&page.principal) {
            return None;
        }
    }
    shell.browser.tab_any(at.0).filter(|t| !t.is_internal())?;
    let site = oxide_net::cookies::site_of(url);
    crate::settings::is_site(&site).then_some((at, site))
}

/// What the user has said for a site.
pub fn permit(shell: &Shell, site: &str, power: Power) -> Permit {
    if shell.private && power == Power::Notifications {
        return Permit::Block;
    }
    match shell.settings.for_site(site, key(power)) {
        "allow" => Permit::Allow,
        "block" => Permit::Block,
        _ => Permit::Ask,
    }
}

/// A page asks for something.
pub fn ask(shell: &mut Shell, clicks: &mut Clicks, from: (TabId, u64), ask: SiteAsk) -> Done {
    let known = asker(shell, from);
    let refused = |ask: &SiteAsk| match *ask {
        SiteAsk::Power(id, _) => Done::Say(from, SiteSaid::Power(id, Permit::Block)),
        SiteAsk::ReadClip(id) => Done::Say(from, SiteSaid::Clip(id, None)),
        SiteAsk::WriteClip(id, _) => Done::Say(from, SiteSaid::Wrote(id, false)),
        SiteAsk::Notify(id, _) => Done::Say(from, SiteSaid::Notice(id, oxide_core::script::NoticeEvent::Error)),
        SiteAsk::CloseNotice(_) => Done::Nothing,
    };
    let Some((root, site)) = known else { return refused(&ask) };
    let acts = |shell: &Shell, clicks: &Clicks| shell.on_screen(root.0, root.1) && clicks.in_page(shell, from.0);
    let (power, id) = match ask {
        SiteAsk::CloseNotice(id) => return Done::CloseNotice(from, id),
        SiteAsk::WriteClip(id, text) => {
            // A click, and nothing more: it can put something there, as Ctrl+C could.
            return if acts(shell, clicks) { Done::Write(from, id, text) } else { Done::Say(from, SiteSaid::Wrote(id, false)) };
        }
        SiteAsk::Notify(id, notice) => {
            return match permit(shell, &site, Power::Notifications) {
                Permit::Allow => Done::Notify(from, id, notice, site),
                _ => Done::Say(from, SiteSaid::Notice(id, oxide_core::script::NoticeEvent::Error)),
            };
        }
        SiteAsk::ReadClip(id) => (Power::Clipboard, id),
        SiteAsk::Power(id, power) => (power, id),
    };
    let reads = matches!(ask, SiteAsk::ReadClip(_));
    match permit(shell, &site, power) {
        Permit::Block => refused(&ask),
        // (Allowed or not, only as the user acts there: not while they are elsewhere.)
        Permit::Allow if reads && !acts(shell, clicks) => refused(&ask),
        Permit::Allow if reads => Done::Read(from, id),
        Permit::Allow => Done::Say(from, SiteSaid::Power(id, Permit::Allow)),
        Permit::Ask => {
            let q = &shell.questions;
            let again = q.asked.contains(&(root.0, root.1, power)) || q.of(root.0, root.1).is_some();
            if again || !acts(shell, clicks) || !clicks.spend(shell, from.0) {
                return match reads {
                    true => refused(&ask),
                    false => Done::Say(from, SiteSaid::Power(id, Permit::Ask)),
                };
            }
            let q = &mut shell.questions;
            q.next += 1;
            q.asked.insert((root.0, root.1, power));
            let what = What::Power { power, ask };
            q.open.push(Question { number: q.next, root, from, what, site, shown: Shown::default(), place: Rect::default() });
            Done::Asked
        }
    }
}

/// The tab that shows the page `(tab, nav)` and its navigation, if every page on the way up
/// is of the same origin, and the site of the page (which may be reached over plain HTTP).
fn around(shell: &Shell, (tab, nav): (TabId, u64)) -> Option<((TabId, u64), String)> {
    let (_, page) = shell.page_of(tab).filter(|(n, _)| *n == nav)?;
    let url = page.principal.named_by()?;
    let mut at = (tab, nav);
    while let Some(f) = shell.frames.get(at.0) {
        at = (f.parent, f.parent_nav);
        let (_, around) = shell.page_of(at.0).filter(|(n, _)| *n == at.1)?;
        if !around.principal.same(&page.principal) {
            return None;
        }
    }
    shell.browser.tab_any(at.0).filter(|t| !t.is_internal())?;
    Some((at, oxide_net::cookies::site_of(url)))
}

fn push_link(shell: &mut Shell, root: (TabId, u64), from: (TabId, u64), site: String, url: String) -> bool {
    let q = &mut shell.questions;
    if q.of(root.0, root.1).is_some() {
        return false;
    }
    q.next += 1;
    let program = url.split_once(':').and_then(|(scheme, _)| oxide_core::external::program(scheme));
    let what = What::Link { url, program };
    q.open.push(Question { number: q.next, root, from, what, site, shown: Shown::default(), place: Rect::default() });
    true
}

/// A page leads to an address another program opens. It is asked about only right after the
/// user did something in it, which this uses up.
pub fn page_link(shell: &mut Shell, clicks: &mut Clicks, from: (TabId, u64), url: &str) -> bool {
    let (Some(url), Some((root, site))) = (oxide_core::external::external(url), around(shell, from)) else { return false };
    let free = shell.questions.of(root.0, root.1).is_none();
    free && shell.on_screen(root.0, root.1)
        && clicks.in_page(shell, from.0)
        && clicks.spend(shell, from.0)
        && push_link(shell, root, from, site, url)
}

/// The user follows a link or enters an address another program opens, in `tab`. `site`:
/// whose link it was (empty: their own).
pub fn own_link(shell: &mut Shell, tab: TabId, site: String, url: &str) -> bool {
    let Some(url) = oxide_core::external::external(url) else { return false };
    if let Some(nav) = shell.frames.get(tab).map(|f| f.nav) {
        // (A frame of another site has nobody asked.)
        let Some((root, site)) = around(shell, (tab, nav)) else { return false };
        return push_link(shell, root, (tab, nav), site, url);
    }
    let Some(nav) = shell.browser.tab_any(tab).map(|t| t.nav) else { return false };
    push_link(shell, (tab, nav), (tab, nav), site, url)
}

/// The user answers a question.
pub fn answer(shell: &mut Shell, QuestionAction(number, said): QuestionAction) -> Done {
    let Some(i) = shell.questions.open.iter().position(|q| q.number == number) else { return Done::Nothing };
    let q = shell.questions.open.remove(i);
    let (power, ask) = match q.what {
        What::Link { url, program } => {
            // The page is still the one it was.
            let there =
                |(t, n): (TabId, u64)| shell.frames.get(t).map(|f| f.nav).or_else(|| shell.browser.tab_any(t).map(|t| t.nav)) == Some(n);
            let open = said == Said::Allow && program.is_some() && there(q.root) && there(q.from);
            return if open { Done::Open(url) } else { Done::Nothing };
        }
        What::Power { power, ask } => (power, ask),
    };
    // The page that asked is still there, and is still whose it was.
    if asker(shell, q.from).is_none_or(|(root, site)| root != q.root || site != q.site) {
        return Done::Nothing;
    }
    let keep = match said {
        Said::Allow => Some("allow"),
        Said::Block => Some("block"),
        Said::Nothing => None,
    };
    if let Some(v) = keep {
        shell.settings.set_site(&q.site, key(power), Some(v));
    }
    match (ask, said) {
        (SiteAsk::ReadClip(id), Said::Allow) => Done::Read(q.from, id),
        (SiteAsk::ReadClip(id), _) => Done::Say(q.from, SiteSaid::Clip(id, None)),
        (SiteAsk::Power(id, _), _) => {
            let p = match said {
                Said::Allow => Permit::Allow,
                Said::Block => Permit::Block,
                Said::Nothing => Permit::Ask,
            };
            Done::Say(q.from, SiteSaid::Power(id, p))
        }
        _ => Done::Nothing,
    }
}

/// An address with its middle left out, if it is long.
fn shortened(url: &str) -> String {
    let chars: Vec<char> = url.chars().collect();
    match chars.len() {
        n if n <= 60 => url.to_string(),
        n => chars[..38].iter().chain(&['\u{2026}']).chain(&chars[n - 20..]).collect(),
    }
}

/// What a page hears.
pub fn message(said: SiteSaid) -> HostMsg {
    HostMsg::Site(said)
}

/// The question of the active tab's page. Returns whether there is one.
pub fn draw(ui: &mut Ui, shell: &mut Shell, area: Rect, actions: &mut Vec<Action>) -> bool {
    let at = shell.browser.active_tab().map(|t| (t.id, t.nav));
    // Everything that is drawn above a question.
    let covered = shell.select.is_some()
        || shell.picker.is_some()
        || shell.page_menu.is_some()
        || shell.bar_menu.is_some()
        || shell.complaint.is_some()
        || shell.shield.open
        || shell.passwords.list.is_some()
        || shell.palette.open
        || shell.clear_data.open
        || shell.arrange.is_open()
        || shell.browser.active_tab().is_some_and(|t| shell.find.is_open(t.id));
    let mut found = None;
    for q in &mut shell.questions.open {
        if Some(q.root) == at && found.is_none() {
            found = Some(q);
        } else {
            q.shown.hide();
        }
    }
    let Some(q) = found else { return false };
    let (number, site) = (q.number, q.site.clone());
    // (Lines, icon, and the buttons.)
    let (site, what, detail, icon, labels) = match &q.what {
        What::Power { power, .. } => {
            let (what, icon) = match power {
                Power::Notifications => ("wants to show notifications", Icon::Bell),
                Power::Clipboard => ("wants to read what you copied", Icon::Copy),
            };
            (site, what.to_string(), None, icon, vec![("Allow", Said::Allow), ("Never", Said::Block)])
        }
        What::Link { url, program } => {
            let scheme = url.split(':').next().unwrap_or_default();
            let (title, what, buttons) = match program {
                Some(program) if site.is_empty() => (format!("Open {program}?"), format!("It opens {scheme} links"), true),
                Some(program) => (site, format!("wants to open {program}"), true),
                None => ("No program".to_string(), format!("Nothing on this computer opens {scheme} links"), false),
            };
            let buttons = if buttons { vec![("Open", Said::Allow), ("Cancel", Said::Nothing)] } else { Vec::new() };
            (title, what, Some(shortened(url)), Icon::Globe, buttons)
        }
    };
    let tk = ui.theme.tokens;
    let p = *ui.theme.p();
    let (bh, pad) = (tk.space.s8.max(tk.type_.title.line_height + tk.space.s2), tk.space.s3);
    let title = tk.type_.title;
    let widths: Vec<f32> = labels.iter().map(|(l, _)| widgets::button_width(ui, l)).collect();
    let left = pad + tk.icon.size + tk.space.s3;
    let mut text_w = ui.measure(&title, &site).width.max(ui.measure(&title, &what).width);
    if let Some(d) = &detail {
        text_w = text_w.max(ui.measure(&tk.type_.body, d).width);
    }
    let w = (left + text_w + pad).max(300.0).min(area.w - tk.space.s4);
    let lines = if detail.is_some() { 3.0 } else { 2.0 } * title.line_height;
    let h = pad + lines + pad + if labels.is_empty() { 0.0 } else { bh + pad };
    let r = Rect::new((area.center().x - w * 0.5).round(), area.y + tk.space.s2, w, h);
    // (A page can move it, by going fullscreen for one.)
    if r != q.place {
        q.shown.hide();
        q.place = r;
    }
    // What lies over it (a page can open a list of choices) hasn't let the user see it: the
    // time until its buttons work begins when nothing does.
    let ready = if covered {
        q.shown.hide();
        false
    } else {
        q.shown.draw(ui.now)
    };
    ui.quad(Quad::shadow(r.translate(0.0, 4.0), tk.radius.md, 16.0, p.shadow));
    ui.panel(r, p.bg_elevated, tk.radius.md, p.border_strong);
    ui.block(id("question.bar"), r);
    let ir = Rect::new(r.x + pad, r.y + pad, tk.icon.size, title.line_height);
    ui.icon(icon, ir, p.text_primary, tk.icon.rest_opacity, p.bg_elevated);
    let b = tk.size.icon_button;
    let line = |i: f32, less: f32| Rect::new(r.x + left, r.y + pad + i * title.line_height, r.w - left - pad - less, title.line_height);
    ui.label(&title, &site, line(0.0, b), p.text_primary, Align::Start, Some(p.bg_elevated));
    ui.label(&tk.type_.body, &what, line(1.0, 0.0), p.text_secondary, Align::Start, Some(p.bg_elevated));
    if let Some(d) = &detail {
        ui.label(&tk.type_.body, d, line(2.0, 0.0), p.text_secondary, Align::Start, Some(p.bg_elevated));
    }
    let close = Rect::new(r.right() - pad * 0.5 - b, r.y + pad * 0.5, b, b);
    if ui.icon_button(id(("question.close", number)), Icon::X, close, p.bg_elevated, true).clicked && ready {
        actions.push(Action::Question(QuestionAction(number, Said::Nothing)));
    }
    let mut x = r.right() - pad;
    for (i, (label, said)) in labels.into_iter().enumerate().rev() {
        x -= widths[i];
        let br = Rect::new(x, r.bottom() - pad - bh, widths[i], bh);
        if widgets::button(ui, id(("question", number, i)), br, label, false, true) && ready {
            actions.push(Action::Question(QuestionAction(number, said)));
        }
        x -= tk.space.s2;
    }
    ui.settle(r, ready);
    true
}
