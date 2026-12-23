//! The ad blocker's panel, under its button in the title bar: what it stopped on this page,
//! and its switches, for this site and for all.

use std::time::SystemTime;

use oxide_gfx::{Color, Quad, Rect};
use oxide_net::filter::{Filters, Status};

use crate::shell::{Action, Shell};
use crate::ui::{Align, Ui, id};
use crate::widgets;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShieldAction {
    /// Block ads on the active tab's site, or don't.
    Site(bool),
    All(bool),
    Update,
}

#[derive(Debug, Default)]
pub struct Shield {
    pub open: bool,
    /// `None`: there is no profile to keep lists in.
    pub filters: Option<Filters>,
    /// Requests stopped on the active tab's page and in its frames.
    pub blocked: usize,
}

/// The site of the active tab, if it has one.
fn site(shell: &Shell) -> Option<oxide_net::Url> {
    let t = shell.browser.active_tab()?;
    oxide_net::Url::parse(t.url()).ok().filter(|u| matches!(u.scheme(), "http" | "https"))
}

/// Whether ads are blocked on the active tab.
pub fn is_on(shell: &Shell) -> bool {
    let Some(f) = &shell.shield.filters else { return false };
    site(shell).map_or(f.is_on(), |u| f.is_on_for(&u))
}

/// A number as people write it.
fn number(n: usize) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

fn lists(s: &Status) -> String {
    if s.updating {
        return "Getting the filter lists…".into();
    }
    if s.rules == 0 {
        return if s.problem.is_some() { "The filter lists couldn't be downloaded".into() } else { "No filter lists yet".into() };
    }
    let rules = number(s.rules);
    if s.problem.is_some() {
        return format!("{rules} rules · the update failed");
    }
    let hours = s.updated.and_then(|t| SystemTime::now().duration_since(t).ok()).map_or(0, |d| d.as_secs() / 3600);
    match hours {
        0 => format!("{rules} rules · checked just now"),
        1 => format!("{rules} rules · checked an hour ago"),
        h @ 2..48 => format!("{rules} rules · checked {h} hours ago"),
        h => format!("{rules} rules · checked {} days ago", h / 24),
    }
}

pub fn draw(ui: &mut Ui, shell: &mut Shell, w: f32, actions: &mut Vec<Action>) {
    let tk = ui.theme.tokens;
    let p = *ui.theme.p();
    let t = ui.animate(id("shield.panel"), if shell.shield.open { 1.0 } else { 0.0 }, tk.motion.base);
    if t <= 0.001 {
        return;
    }
    let Some(filters) = shell.shield.filters.clone() else {
        shell.shield.open = false;
        return;
    };
    let site = site(shell);
    let (title, meta) = (tk.type_.title, tk.type_.meta);
    let (pad, row) = (tk.space.s4, tk.space.s8);
    let rows = 1 + usize::from(site.is_some());
    let pw = 340.0f32.min(w - tk.space.s4);
    let ph =
        pad + title.line_height + tk.space.s1 + meta.line_height + tk.space.s4 + (rows as f32 + 1.0) * (row + tk.space.s2) + tk.space.s3;
    let r = Rect::new((w - pw - tk.space.s4).round(), tk.size.titlebar + tk.space.s1 - (1.0 - t) * tk.space.s2, pw, ph);
    // A click elsewhere closes it; the button that opens it closes it by itself.
    let button = shell.shield_button;
    if shell.shield.open && ui.input.pressed && ui.input.mouse.is_some_and(|m| !r.contains(m) && !button.contains(m)) {
        shell.shield.open = false;
    }
    ui.quad(Quad::shadow(r.translate(0.0, 8.0), tk.radius.lg, 24.0, p.shadow.fade(t)));
    ui.quad(Quad::rect(r, p.bg_elevated.fade(t)).radius(tk.radius.lg).border(tk.size.hairline, p.border_strong.fade(t)));
    ui.block(id("shield.block"), r);
    if t < 0.98 {
        return;
    }
    let bg = p.bg_elevated;
    let (x, iw) = (r.x + pad, r.w - 2.0 * pad);
    let mut y = r.y + pad;
    ui.label(&title, "Ad Blocker", Rect::new(x, y, iw, title.line_height), p.text_primary, Align::Start, None);
    y += title.line_height + tk.space.s1;
    let (on, here) = (filters.is_on(), is_on(shell));
    let what = match shell.shield.blocked {
        _ if !on => "It is off.".into(),
        _ if !here => "It is off for this site.".into(),
        0 => "Nothing blocked on this page.".into(),
        1 => "1 request blocked on this page.".into(),
        n => format!("{} requests blocked on this page.", number(n)),
    };
    ui.label(&meta, &what, Rect::new(x, y, iw, meta.line_height), p.text_secondary, Align::Start, Some(bg));
    y += meta.line_height + tk.space.s4;
    let mut line = |ui: &mut Ui, key: &str, text: &str, color: Color, button: &str, enabled: bool| {
        let bw = widgets::button_width(ui, button);
        let clicked = widgets::button(ui, id(key), Rect::new(r.right() - pad - bw, y, bw, row), button, false, enabled);
        ui.label(&meta, text, Rect::new(x, y, iw - bw - tk.space.s2, row), color, Align::Start, Some(bg));
        y += row + tk.space.s2;
        clicked
    };
    if let Some(u) = &site {
        let name = oxide_net::cookies::site_of(u);
        if line(ui, "shield.site", &name, p.text_primary, if here { "Turn off" } else { "Turn on" }, on) {
            actions.push(Action::Shield(ShieldAction::Site(!here)));
        }
    }
    if line(ui, "shield.all", "All sites", p.text_primary, if on { "Turn off" } else { "Turn on" }, true) {
        actions.push(Action::Shield(ShieldAction::All(!on)));
    }
    let status = filters.status();
    if line(ui, "shield.update", &lists(&status), p.text_tertiary, "Update", !status.updating) {
        actions.push(Action::Shield(ShieldAction::Update));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_says_how_the_lists_are() {
        assert_eq!((number(7), number(1234), number(141_798)), ("7".into(), "1,234".into(), "141,798".into()));
        let hour = |h: u64| Some(SystemTime::now() - std::time::Duration::from_secs(h * 3600 + 5));
        let s = |rules, updated, problem: Option<&str>| Status { rules, updated, updating: false, problem: problem.map(str::to_string) };
        assert_eq!(lists(&s(0, None, None)), "No filter lists yet");
        assert_eq!(lists(&s(5000, hour(3), None)), "5,000 rules · checked 3 hours ago");
        assert_eq!(lists(&s(5000, hour(80), None)), "5,000 rules · checked 3 days ago");
        assert!(lists(&s(5000, hour(80), Some("x"))).contains("failed"));
        assert!(lists(&Status { updating: true, ..s(0, None, None) }).contains("Getting"));
    }
}
