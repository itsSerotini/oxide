//! The ad blocker: how many requests it stopped, on its button; and its panel under that,
//! with what it stopped here and by which list, its switches for this site and for all, the
//! lists, and the user's own rules.

use std::collections::HashMap;
use std::time::SystemTime;

use oxide_gfx::{Color, Quad, Rect};
use oxide_net::filter::{BlockedBy, Filters, Status};

use crate::icons::Icon;
use crate::settings::{Section, find};
use crate::shell::{Action, Shell};
use crate::text_field::{Options, text_field};
use crate::ui::{Align, Ui, id};
use crate::widgets;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShieldAction {
    /// Block ads on the active tab's site, or don't.
    Site(bool),
    All(bool),
    Update,
}

/// The parts of the panel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum Part {
    #[default]
    Blocked,
    Lists,
    Rules,
}

/// What was stopped of a server, by a list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stopped {
    pub server: String,
    pub by: BlockedBy,
    pub count: usize,
}

#[derive(Debug, Default)]
pub struct Shield {
    pub open: bool,
    /// `None`: there is no profile to keep lists in.
    pub filters: Option<Filters>,
    /// Requests stopped on the active tab's page and in its frames.
    pub blocked: usize,
    /// The last of them, while the panel is open.
    pub stopped: Vec<Stopped>,
    part: Part,
    scroll: f32,
    /// Rules that were typed and don't count yet.
    draft: Option<String>,
}

/// Puts what was stopped together by server and list, the most first.
pub fn by_server(all: impl IntoIterator<Item = (String, oxide_net::Destination, BlockedBy)>) -> Vec<Stopped> {
    let mut at: HashMap<(String, BlockedBy), usize> = HashMap::new();
    let mut out: Vec<Stopped> = Vec::new();
    for (url, _, by) in all {
        let server = oxide_core::host_of(&url);
        let i = *at.entry((server.clone(), by.clone())).or_insert(out.len());
        if i == out.len() {
            out.push(Stopped { server, by, count: 0 });
        }
        out[i].count += 1;
    }
    out.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| a.server.cmp(&b.server)));
    out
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

/// On the button at `r`: how many requests were stopped here, or that none are.
pub fn mark(ui: &mut Ui, shell: &Shell, r: Rect, bg: Color) {
    let tk = ui.theme.tokens;
    let p = *ui.theme.p();
    if shell.shield.filters.is_none() {
        return;
    }
    if !is_on(shell) {
        let (c, d) = (r.center(), tk.icon.size * 0.5);
        let line = |w: f32, color: Color| {
            Quad::segment(oxide_gfx::Point::new(c.x - d, c.y - d), oxide_gfx::Point::new(c.x + d, c.y + d), w, color)
        };
        ui.quad(line(tk.icon.stroke * 3.0, bg));
        ui.quad(line(tk.icon.stroke, p.text_primary));
        return;
    }
    let text = match shell.shield.blocked {
        0 => return,
        n @ 1..=99 => n.to_string(),
        _ => "99+".into(),
    };
    let style = oxide_gfx::TextStyle { size: 9.0, line_height: tk.space.s3, weight: 600, ..tk.type_.meta };
    let w = (ui.measure(&style, &text).width + tk.space.s1 + 2.0).ceil().max(tk.space.s3);
    let b = Rect::new((r.right() - w + 2.0).round(), (r.bottom() - tk.space.s3).round(), w, tk.space.s3);
    ui.fill(b.inset(-1.0), bg, tk.radius.full.min(b.h * 0.5 + 1.0));
    ui.fill(b, p.text_secondary, tk.radius.full.min(b.h * 0.5));
    ui.label(&style, &text, b, p.bg_sidebar, Align::Center, None);
}

/// A number as people write it.
pub fn number(n: usize) -> String {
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

pub fn lists(s: &Status) -> String {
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

pub fn draw(ui: &mut Ui, shell: &mut Shell, w: f32, h: f32, actions: &mut Vec<Action>) {
    let tk = ui.theme.tokens;
    let p = *ui.theme.p();
    // What was typed counts, however the panel was closed.
    if !shell.shield.open
        && let Some(rules) = shell.shield.draft.take()
    {
        shell.settings.set("blocker.rules", &rules);
        ui.wants_redraw = true;
    }
    let t = ui.animate(id("shield.panel"), if shell.shield.open { 1.0 } else { 0.0 }, tk.motion.base);
    if t <= 0.001 {
        return;
    }
    let Some(filters) = shell.shield.filters.clone() else {
        shell.shield.open = false;
        return;
    };
    let site = shell.browser.active_tab().and_then(|t| shell.site_of(t.id));
    let (title, body, meta) = (tk.type_.title, tk.type_.body, tk.type_.meta);
    let (pad, row) = (tk.space.s4, tk.space.s8);
    let rows = 1 + usize::from(site.is_some());
    let pw = 380.0f32.min(w - tk.space.s4);
    let fixed = pad + tk.size.icon_button + meta.line_height + tk.space.s3 + rows as f32 * row + tk.space.s3 + row + tk.space.s3 + pad;
    let list_h = 248.0f32.min(h - tk.size.titlebar - tk.space.s4 - fixed).max(tk.space.s12);
    let ph = fixed + list_h;
    // Under its button, wherever that is.
    let button = shell.shield_button;
    let (bx, by) = if button.w > 0.0 { (button.right(), button.bottom()) } else { (w - tk.space.s4, tk.size.titlebar) };
    let x = (bx - pw + tk.space.s6).clamp(tk.space.s2, (w - pw - tk.space.s2).max(tk.space.s2));
    let y = if by + ph + tk.space.s2 < h { by + tk.space.s1 } else { (h - ph - tk.space.s2).max(tk.space.s1) };
    let r = Rect::new(x.round(), y.round() - (1.0 - t) * tk.space.s2, pw, ph);
    // A click elsewhere closes it; the button that opens it closes it by itself.
    if shell.shield.open && ui.input.pressed && ui.input.mouse.is_some_and(|m| !r.contains(m) && !button.contains(m)) {
        shell.shield.open = false;
    }
    ui.quad(Quad::shadow(r.translate(0.0, 8.0), tk.radius.lg, 24.0, p.shadow.fade(t)));
    ui.quad(Quad::rect(r, p.bg_elevated.fade(t)).radius(tk.radius.lg).border(tk.size.hairline, p.border_strong.fade(t)));
    ui.block(id("shield.block"), r);
    shell.over.push(r);
    if t < 0.98 {
        return;
    }
    let bg = p.bg_elevated;
    let (x, iw) = (r.x + pad, r.w - 2.0 * pad);
    let mut y = r.y + pad;
    let b = tk.size.icon_button;
    ui.label(&title, "Ad blocker", Rect::new(x, y, iw - b, b), p.text_primary, Align::Start, None);
    let gear = Rect::new(r.right() - pad - b, y, b, b);
    let resp = ui.icon_button(id("shield.settings"), Icon::Settings, gear, bg, true);
    if resp.hovered || resp.focused {
        shell.tip = Some(("All settings of the ad blocker".into(), None, gear));
    }
    if resp.clicked {
        shell.shield.open = false;
        actions.push(Action::OpenSettings(Section::Blocker));
    }
    y += b;
    let (on, here) = (filters.is_on(), is_on(shell));
    let what = match shell.shield.blocked {
        _ if !on => "It is off.".into(),
        _ if !here => "It is off for this site.".into(),
        0 => "Nothing blocked on this page.".into(),
        1 => "1 request blocked on this page.".into(),
        n => format!("{} requests blocked on this page.", number(n)),
    };
    ui.label(&meta, &what, Rect::new(x, y, iw, meta.line_height), p.text_secondary, Align::Start, Some(bg));
    y += meta.line_height + tk.space.s3;
    let (sw, sh) = (tk.space.s10, tk.space.s6);
    let mut line = |ui: &mut Ui, key: &str, text: &str, value: bool, enabled: bool| {
        let s = Rect::new(r.right() - pad - sw, y + (row - sh) * 0.5, sw, sh);
        let color = if enabled { p.text_primary } else { p.text_tertiary };
        ui.label(&body, text, Rect::new(x, y, iw - sw - tk.space.s2, row), color, Align::Start, Some(bg));
        y += row;
        widgets::switch(ui, id(key), s, value) && enabled
    };
    if let Some(name) = &site
        && line(ui, "shield.site", &format!("Block on {name}"), here, on)
    {
        actions.push(Action::Shield(ShieldAction::Site(!here)));
    }
    if line(ui, "shield.all", "Block on all sites", on, true) {
        actions.push(Action::Shield(ShieldAction::All(!on)));
    }
    y += tk.space.s3;
    let parts = [Part::Blocked, Part::Lists, Part::Rules];
    let at = parts.iter().position(|q| *q == shell.shield.part).unwrap_or(0);
    if let Some(i) = widgets::segmented(ui, id("shield.part"), Rect::new(x, y, iw, row), &["Blocked here", "Lists", "My rules"], at) {
        (shell.shield.part, shell.shield.scroll) = (parts[i], 0.0);
    }
    y += row + tk.space.s3;
    let area = Rect::new(x, y, iw, r.bottom() - pad - y);
    match shell.shield.part {
        Part::Blocked => blocked(ui, shell, area, here),
        Part::Lists => list_picker(ui, shell, area, &filters.status(), actions),
        Part::Rules => rules(ui, shell, area, actions),
    }
}

/// Moves a list of `long` px in `area` with the wheel, and with what has the keyboard.
fn scrolled(ui: &mut Ui, scroll: &mut f32, area: Rect, long: f32) -> f32 {
    if ui.input.mouse.is_some_and(|m| area.contains(m)) {
        *scroll += ui.input.scroll;
    }
    *scroll = scroll.clamp(0.0, (long - area.h).max(0.0)).round();
    if long > area.h {
        let tk = ui.theme.tokens;
        let (h, w) = ((area.h * area.h / long).max(tk.space.s6), tk.space.s1);
        let y = area.y + (area.h - h) * *scroll / (long - area.h);
        let c = ui.theme.p().text_tertiary.fade(0.5);
        ui.fill(Rect::new(area.right() + tk.space.s1, y, w, h), c, tk.radius.full.min(w * 0.5));
    }
    *scroll
}

/// What was stopped on this page, by server.
fn blocked(ui: &mut Ui, shell: &mut Shell, area: Rect, here: bool) {
    let tk = ui.theme.tokens;
    let p = *ui.theme.p();
    let (body, meta) = (tk.type_.body, tk.type_.meta);
    let bg = p.bg_elevated;
    if shell.shield.stopped.is_empty() {
        let text = if here { "Ads and trackers this page asks for are listed here." } else { "Nothing is blocked here." };
        ui.label(&meta, text, area, p.text_tertiary, Align::Center, None);
        return;
    }
    let row = body.line_height + meta.line_height + tk.space.s2;
    let long = row * shell.shield.stopped.len() as f32;
    let at = scrolled(ui, &mut shell.shield.scroll, area, long);
    let prev = ui.push_clip(area);
    for (i, s) in shell.shield.stopped.iter().enumerate() {
        let y = area.y + i as f32 * row - at;
        if y + row < area.y || y > area.bottom() {
            continue;
        }
        let count = if s.count > 1 { format!("{}\u{d7}", number(s.count)) } else { String::new() };
        let cw = ui.measure(&meta, &count).width.ceil();
        ui.label(
            &body,
            &s.server,
            Rect::new(area.x, y, area.w - cw - tk.space.s2, body.line_height),
            p.text_primary,
            Align::Start,
            Some(bg),
        );
        ui.label(&meta, &count, Rect::new(area.right() - cw, y, cw + 1.0, body.line_height), p.text_secondary, Align::Start, None);
        let by = match &s.by.rule {
            Some(rule) => format!("{}: {rule}", s.by.list),
            None => format!("By {}", s.by.list),
        };
        ui.label(&meta, &by, Rect::new(area.x, y + body.line_height, area.w, meta.line_height), p.text_secondary, Align::Start, Some(bg));
    }
    ui.restore_clip(prev);
}

fn list_picker(ui: &mut Ui, shell: &mut Shell, area: Rect, status: &Status, actions: &mut Vec<Action>) {
    let tk = ui.theme.tokens;
    let p = *ui.theme.p();
    let (body, meta) = (tk.type_.body, tk.type_.meta);
    let foot = tk.space.s8;
    let bw = widgets::button_width(ui, "Update");
    let fy = area.bottom() - foot;
    ui.label(
        &meta,
        &lists(status),
        Rect::new(area.x, fy, area.w - bw - tk.space.s2, foot),
        p.text_tertiary,
        Align::Start,
        Some(p.bg_elevated),
    );
    if widgets::button(ui, id("shield.update"), Rect::new(area.right() - bw, fy, bw, foot), "Update", false, !status.updating) {
        actions.push(Action::Shield(ShieldAction::Update));
    }
    let area = Rect::new(area.x, area.y, area.w, area.h - foot - tk.space.s2);
    let names = oxide_net::filter::list_names();
    let row = body.line_height + meta.line_height + tk.space.s2;
    let mut on: Vec<String> = shell.settings.get("blocker.lists").split_whitespace().map(str::to_string).collect();
    let mut changed = false;
    let (long, view) = (row * names.len() as f32, area);
    let at = scrolled(ui, &mut shell.shield.scroll, area, long);
    let prev = ui.push_clip(area);
    for (i, name) in names.iter().enumerate() {
        let Some((title, about)) = oxide_net::filter::about(name) else { continue };
        let r = Rect::new(area.x, area.y + i as f32 * row - at, area.w, row);
        let has = on.iter().any(|n| n == name);
        let mut v = has;
        let key = id(("shield.list", name));
        widgets::checkbox(ui, key, r, &mut v, title, about);
        // The keyboard brings it into view.
        if ui.state.focus == Some(key) && ui.state.focus_visible && r.h <= view.h && (r.y < view.y || r.bottom() > view.bottom()) {
            shell.shield.scroll += if r.y < view.y { r.y - view.y } else { r.bottom() - view.bottom() };
            ui.wants_redraw = true;
        }
        if v != has {
            changed = true;
            if v { on.push(name.to_string()) } else { on.retain(|n| n != name) }
        }
    }
    ui.restore_clip(prev);
    if changed {
        shell.settings.set("blocker.lists", &on.join(" "));
        ui.wants_redraw = true;
    }
}

fn rules(ui: &mut Ui, shell: &mut Shell, area: Rect, actions: &mut Vec<Action>) {
    let tk = ui.theme.tokens;
    let p = *ui.theme.p();
    let meta = tk.type_.meta;
    let foot = tk.space.s8;
    let now = shell.settings.get("blocker.rules").to_string();
    let field = Rect::new(area.x, area.y, area.w, area.h - foot - tk.space.s2);
    let hint = "||ads.example.com^";
    let out = text_field(ui, id("shield.rules"), field, &now, Options { hint, mono: true, lines: true, ..Options::default() });
    if let Some(t) = out.changed {
        shell.shield.draft = Some(t);
    }
    if out.cancelled {
        shell.shield.draft = None;
    }
    let bad = shell.shield.draft.as_deref().and_then(|t| find("blocker.rules")?.kind.bad_line(t)).map(str::to_string);
    if let Some(t) = out.left.or_else(|| out.entered.then(|| shell.shield.draft.clone()).flatten()) {
        shell.settings.set("blocker.rules", &t);
        shell.shield.draft = None;
        ui.wants_redraw = true;
    }
    let label = "Use and reload";
    let bw = widgets::button_width(ui, label);
    let fy = area.bottom() - foot;
    let text = match bad {
        Some(l) => format!("Not a rule: {l}"),
        None => "One a line, as in filter lists.".into(),
    };
    ui.label(&meta, &text, Rect::new(area.x, fy, area.w - bw - tk.space.s2, foot), p.text_tertiary, Align::Start, Some(p.bg_elevated));
    if widgets::button(ui, id("shield.rules.use"), Rect::new(area.right() - bw, fy, bw, foot), label, false, true) {
        actions.push(Action::Run(crate::commands::Command::Reload));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_says_how_the_lists_are() {
        assert_eq!((number(7), number(1234), number(141_798)), ("7".into(), "1,234".into(), "141,798".into()));
        let hour = |h: u64| Some(SystemTime::now() - std::time::Duration::from_secs(h * 3600 + 5));
        let s = |rules, updated, problem: Option<&str>| Status {
            rules,
            updated,
            updating: false,
            problem: problem.map(str::to_string),
            lists: Vec::new(),
        };
        assert_eq!(lists(&s(0, None, None)), "No filter lists yet");
        assert_eq!(lists(&s(5000, hour(3), None)), "5,000 rules · checked 3 hours ago");
        assert_eq!(lists(&s(5000, hour(80), None)), "5,000 rules · checked 3 days ago");
        assert!(lists(&s(5000, hour(80), Some("x"))).contains("failed"));
        assert!(lists(&Status { updating: true, ..s(0, None, None) }).contains("Getting"));
    }

    #[test]
    fn what_was_stopped_is_counted_by_server_and_list() {
        let by = |list: &str| BlockedBy { list: list.into(), rule: None };
        let d = oxide_net::Destination::Script;
        let all = [("https://a.test/1", "X"), ("https://b.test/", "X"), ("https://b.test/2", "X"), ("https://b.test/3", "Y")];
        let out = by_server(all.map(|(u, l)| (u.to_string(), d, by(l))));
        let short: Vec<_> = out.iter().map(|s| (s.server.as_str(), &*s.by.list, s.count)).collect();
        assert_eq!(short, [("b.test", "X", 2), ("a.test", "X", 1), ("b.test", "Y", 1)]);
    }
}
