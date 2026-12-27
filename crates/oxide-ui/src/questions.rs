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
    pub power: Power,
    pub site: String,
    /// The page's number for it.
    ask: SiteAsk,
    shown: Shown,
    place: Rect,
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
            q.open.push(Question { number: q.next, root, from, power, site, ask, shown: Shown::default(), place: Rect::default() });
            Done::Asked
        }
    }
}

/// The user answers a question.
pub fn answer(shell: &mut Shell, QuestionAction(number, said): QuestionAction) -> Done {
    let Some(i) = shell.questions.open.iter().position(|q| q.number == number) else { return Done::Nothing };
    let q = shell.questions.open.remove(i);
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
        shell.settings.set_site(&q.site, key(q.power), Some(v));
    }
    match (q.ask, said) {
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

/// What a page hears.
pub fn message(said: SiteSaid) -> HostMsg {
    HostMsg::Site(said)
}

/// The question of the active tab's page. Returns whether there is one.
pub fn draw(ui: &mut Ui, shell: &mut Shell, area: Rect, actions: &mut Vec<Action>) -> bool {
    let at = shell.browser.active_tab().map(|t| (t.id, t.nav));
    let mut found = None;
    for q in &mut shell.questions.open {
        if Some(q.root) == at && found.is_none() {
            found = Some(q);
        } else {
            q.shown.hide();
        }
    }
    let Some(q) = found else { return false };
    let (number, power, site) = (q.number, q.power, q.site.clone());
    let (what, icon) = match power {
        Power::Notifications => ("wants to show notifications", Icon::Bell),
        Power::Clipboard => ("wants to read what you copied", Icon::Copy),
    };
    let tk = ui.theme.tokens;
    let p = *ui.theme.p();
    let (bh, pad) = (tk.space.s8.max(tk.type_.title.line_height + tk.space.s2), tk.space.s3);
    let title = tk.type_.title;
    let labels = [("Allow", Said::Allow), ("Never", Said::Block)];
    let widths = labels.map(|(l, _)| widgets::button_width(ui, l));
    let left = pad + tk.icon.size + tk.space.s3;
    let text_w = ui.measure(&title, &site).width.max(ui.measure(&title, what).width);
    let w = (left + text_w + pad).max(300.0).min(area.w - tk.space.s4);
    let lines = 2.0 * title.line_height;
    let h = pad + lines + pad + bh + pad;
    let r = Rect::new((area.center().x - w * 0.5).round(), area.y + tk.space.s2, w, h);
    // (A page can move it, by going fullscreen for one.)
    if r != q.place {
        q.shown.hide();
        q.place = r;
    }
    let ready = q.shown.draw(ui.now);
    ui.quad(Quad::shadow(r.translate(0.0, 4.0), tk.radius.md, 16.0, p.shadow));
    ui.panel(r, p.bg_elevated, tk.radius.md, p.border_strong);
    ui.block(id("question.bar"), r);
    let ir = Rect::new(r.x + pad, r.y + pad, tk.icon.size, title.line_height);
    ui.icon(icon, ir, p.text_primary, tk.icon.rest_opacity, p.bg_elevated);
    let b = tk.size.icon_button;
    let line = |i: f32, less: f32| Rect::new(r.x + left, r.y + pad + i * title.line_height, r.w - left - pad - less, title.line_height);
    ui.label(&title, &site, line(0.0, b), p.text_primary, Align::Start, Some(p.bg_elevated));
    ui.label(&tk.type_.body, what, line(1.0, 0.0), p.text_secondary, Align::Start, Some(p.bg_elevated));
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
