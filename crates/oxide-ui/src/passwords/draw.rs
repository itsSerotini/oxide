//! How the list at a field and the question whether to keep a password look.

use oxide_gfx::{Quad, Rect, TextStyle};
use oxide_pass::source::{Choice, Kind, Offer, Ready};
use oxide_pass::{Origin, Secret};

use super::fields::Part;
use super::{List, PasswordAction, Stage};
use crate::icons::Icon;
use crate::shell::{Action, Shell};
use crate::text_field::{Options, text_field};
use crate::ui::{Align, CursorKind, Ui, id};
use crate::widgets;

/// A row of the list.
#[derive(Debug, Clone, PartialEq)]
pub enum Row {
    Account(Choice),
    Make(Secret),
    /// The field for the main password.
    Unlock,
    Open(&'static str),
    Text(String),
    /// A manager, and whether it is the one in use.
    Use(Kind, bool),
    Manage,
    Another,
}

impl Row {
    /// What a click on it does.
    pub fn does(&self) -> Option<PasswordAction> {
        Some(match self {
            Row::Account(c) => PasswordAction::Pick(c.id.clone()),
            Row::Make(_) => PasswordAction::Make,
            Row::Open(_) => PasswordAction::Open,
            Row::Use(k, _) => PasswordAction::Use(*k),
            Row::Manage => PasswordAction::Manage,
            Row::Another => PasswordAction::Managers,
            Row::Unlock | Row::Text(_) => return None,
        })
    }
}

pub fn rows(l: &List, kind: Kind) -> Vec<Row> {
    if l.managers {
        return Kind::ALL.map(|k| Row::Use(k, k == kind)).to_vec();
    }
    let mut v = Vec::new();
    match &l.stage {
        Stage::Asking => v.push(Row::Text(match kind {
            Kind::KeePassXc => "Waiting for KeePassXC…".into(),
            _ => "One moment…".into(),
        })),
        Stage::Not(why) => v.push(Row::Text(why.clone())),
        Stage::There(Ready::NeedsPassword, _) => v.push(Row::Unlock),
        Stage::There(Ready::Closed, _) => v.push(Row::Open("Unlock KeePassXC")),
        Stage::There(Ready::Unlinked, _) => v.push(Row::Open("Connect Oxide with KeePassXC")),
        Stage::There(Ready::Yes, all) => {
            v.extend(all.iter().cloned().map(Row::Account));
            if let Some(p) = &l.made {
                v.push(Row::Make(p.clone()));
            }
            if v.is_empty() {
                v.push(Row::Text("No passwords for this site yet".into()));
            }
        }
    }
    if let Some(n) = &l.note {
        v.push(Row::Text(n.clone()));
    }
    if kind == Kind::Oxide {
        v.push(Row::Manage);
    }
    v.push(Row::Another);
    v
}

/// Whether there is something in it that is worth a list nobody asked for.
pub fn is_worth_it(l: &List) -> bool {
    l.asked
        || l.managers
        || l.note.is_some()
        || match &l.stage {
            Stage::Asking => false,
            Stage::There(Ready::Yes, all) => !all.is_empty() || l.made.is_some() && l.part == Part::New,
            Stage::There(..) | Stage::Not(_) => true,
        }
}

/// A host, whose end is what says whose it is: that stays where there is no room for all.
fn host(ui: &mut Ui, style: &TextStyle, o: &Origin, w: f32) -> String {
    let whole = o.to_string();
    let whole = whole.strip_prefix("https://").unwrap_or(&whole).to_string();
    let mut rest = whole.as_str();
    let mut shown = whole.clone();
    while ui.measure(style, &shown).width > w && rest.chars().count() > 1 {
        rest = &rest[rest.char_indices().nth(1).map_or(rest.len(), |(i, _)| i)..];
        shown = format!("…{rest}");
    }
    shown
}

fn dots(p: &Secret) -> String {
    "•".repeat(p.show().chars().count().min(12))
}

fn who(name: &str) -> &str {
    if name.is_empty() { "No user name" } else { name }
}

/// The list at a field.
pub fn list(ui: &mut Ui, shell: &mut Shell, w: f32, h: f32, actions: &mut Vec<Action>) {
    let kind = super::kind(&shell.settings);
    let Some(l) = shell.passwords.list.as_ref().filter(|l| is_worth_it(l)) else { return };
    let seen = shell.views.get(&l.at.tab).map(|v| shell.on_tab(l.at.tab, v.0).zoomed(shell.zoom_of(l.at.tab)));
    let anchor = crate::select_popup::anchor(shell, l.at.tab, l.at.node);
    // (Only at a field that can be seen: it is what the list is about.)
    let anchor = anchor.filter(|a| super::is_there(shell, l) && a.w > 1.0 && a.h > 1.0 && seen.is_some_and(|s| s.contains(a.center())));
    let Some(l) = shell.passwords.list.as_mut() else { return };
    let Some(anchor) = anchor else { return l.shown.hide() };
    let tk = ui.theme.tokens;
    let p = *ui.theme.p();
    let (pad, row_h, tall) = (tk.space.s1, tk.size.palette_row - tk.space.s2, tk.size.palette_row + tk.space.s2);
    let pw = anchor.w.clamp(300.0, 420.0).min(w - tk.space.s4).round();
    let inner = pw - 2.0 * pad - 2.0 * tk.space.s3;
    let small = tk.type_.label;
    let all = rows(l, kind);
    let texts: Vec<Vec<String>> =
        all.iter().map(|r| if let Row::Text(t) = r { widgets::wrap(ui, &small, t, inner) } else { Vec::new() }).collect();
    let height = |r: &Row, t: &[String]| match r {
        Row::Text(_) => t.len() as f32 * small.line_height + tk.space.s3,
        Row::Unlock => 2.0 * tk.space.s2 + tk.size.tab + small.line_height + tk.space.s2,
        Row::Account(c) if !c.about.is_empty() => tall,
        Row::Make(_) => tall,
        _ => row_h,
    };
    let content: f32 = all.iter().zip(&texts).map(|(r, t)| height(r, t)).sum();
    let head = row_h;
    let ph = (head + content + 2.0 * pad).min(h - tk.space.s4).round();
    let below = anchor.bottom() + 2.0;
    let y = if below + ph <= h || anchor.y - ph - 2.0 < 0.0 { below.min(h - ph).max(0.0) } else { anchor.y - ph - 2.0 };
    let panel = Rect::new(anchor.x.min(w - pw).max(0.0).round(), y.round(), pw, ph);
    // (It has just moved, or shows other things: that click was meant for what was there before.)
    if panel != l.place || all != l.rows {
        l.shown.hide();
        (l.place, l.rows) = (panel, all.clone());
    }
    let ready = l.shown.draw(ui.now);
    ui.quad(Quad::shadow(panel.translate(0.0, 6.0), tk.radius.md, 16.0, p.shadow));
    ui.panel(panel, p.bg_elevated, tk.radius.md, p.border_strong);
    ui.block(id("passwords.panel"), panel);
    let line = |y: f32, h: f32| Rect::new(panel.x + pad + tk.space.s3, y, inner, h);
    // Whose page it is, always: a frame may be of another one than the page around it.
    let title = line(panel.y + pad, head);
    let what = if l.managers { "Keep passwords with" } else { "For" };
    let ww = ui.label(&small, what, title, p.text_tertiary, Align::Start, None).width;
    if !l.managers {
        let room = title.w - ww - tk.space.s2;
        let name = host(ui, &small, &l.origin, room);
        ui.label(&small, &name, Rect::new(title.x + ww + tk.space.s2, title.y, room, title.h), p.text_primary, Align::Start, None);
    }
    let mut y = panel.y + pad + head;
    let (mut hover, mut chosen) = (l.hover, None);
    let prev = ui.push_clip(panel.inset(pad));
    for (i, (r, t)) in all.iter().zip(&texts).enumerate() {
        let rh = height(r, t);
        let rr = Rect::new(panel.x + pad, y, panel.w - 2.0 * pad, rh);
        y += rh;
        let does = r.does();
        if does.is_some() {
            let resp = ui.interact(id(("passwords.row", i)), rr, false);
            if resp.hovered {
                ui.cursor = CursorKind::Pointer;
                if ui.input.mouse_moved && ready {
                    hover = Some(i);
                }
            }
            if hover == Some(i) {
                ui.fill(rr, p.bg_hover, tk.radius.sm);
            }
            if resp.clicked && ready {
                chosen = does;
            }
        }
        let icon = |ui: &mut Ui, icon: Icon| {
            let ir = Rect::new(rr.x + tk.space.s3, rr.y, tk.icon.size, rr.h);
            ui.icon(icon, ir, p.text_primary, tk.icon.rest_opacity, p.bg_elevated);
        };
        let left = tk.space.s3 + tk.icon.size + tk.space.s3;
        let right = Rect::new(rr.x + left, rr.y, rr.w - left - tk.space.s3, rr.h);
        let (body, dim) = (tk.type_.body, p.text_secondary);
        let two = |ui: &mut Ui, a: &str, b: &str| {
            let all = body.line_height + small.line_height;
            let top = rr.y + ((rr.h - all) * 0.5).round();
            ui.label(&body, a, Rect::new(right.x, top, right.w, body.line_height), p.text_primary, Align::Start, None);
            ui.label(&small, b, Rect::new(right.x, top + body.line_height, right.w, small.line_height), dim, Align::Start, None);
        };
        match r {
            Row::Account(c) => {
                icon(ui, Icon::Key);
                if c.about.is_empty() {
                    ui.label(&body, who(&c.username), right, p.text_primary, Align::Start, None);
                } else {
                    two(ui, who(&c.username), &c.about);
                }
            }
            Row::Make(s) => {
                icon(ui, Icon::Shield);
                two(ui, "Use a strong password", s.show());
            }
            Row::Open(label) => {
                icon(ui, Icon::LockOpen);
                ui.label(&body, label, right, p.text_primary, Align::Start, None);
            }
            Row::Use(k, on) => {
                if *on {
                    icon(ui, Icon::Check);
                }
                ui.label(&body, k.title(), right, p.text_primary, Align::Start, None);
            }
            Row::Manage | Row::Another => {
                let label = if *r == Row::Manage { "Manage passwords" } else { "Use another password manager" };
                ui.label(&small, label, Rect::new(rr.x + tk.space.s3, rr.y, inner, rr.h), dim, Align::Start, None);
            }
            Row::Text(_) => {
                for (n, s) in t.iter().enumerate() {
                    let y = rr.y + tk.space.s1 + n as f32 * small.line_height;
                    ui.label(&small, s, line(y, small.line_height), dim, Align::Start, None);
                }
            }
            Row::Unlock => {
                let y = rr.y + tk.space.s2;
                ui.label(&small, "Your passwords are locked", line(y, small.line_height), dim, Align::Start, None);
                let field = line(y + small.line_height + tk.space.s2, tk.size.tab);
                if let Some(s) = main_password(ui, id("passwords.unlock"), field, &mut l.unlock) {
                    chosen = Some(PasswordAction::Unlock(s));
                }
            }
        }
    }
    ui.restore_clip(prev);
    ui.settle(panel, ready);
    l.hover = hover;
    if let Some(a) = chosen {
        actions.push(Action::Password(a));
    }
}

/// The field for the main password, with a button. Returns it once the user is done.
fn main_password(ui: &mut Ui, key: crate::ui::Id, r: Rect, text: &mut Secret) -> Option<Secret> {
    let tk = ui.theme.tokens;
    let bw = widgets::button_width(ui, "Unlock");
    let o = Options { hint: "Main password", secret: true, ..Options::default() };
    let out = text_field(ui, key, Rect::new(r.x, r.y, r.w - bw - tk.space.s2, r.h), text.show(), o);
    if let Some(t) = out.changed {
        *text = Secret::new(t);
    }
    let go = widgets::button(ui, key ^ 1, Rect::new(r.right() - bw, r.y, bw, r.h), "Unlock", false, true);
    ((go || out.entered) && !text.is_empty()).then(|| std::mem::take(text))
}

/// The question whether to keep a password, for the tab in front. Returns whether there is one.
pub fn save(ui: &mut Ui, shell: &mut Shell, area: Rect, actions: &mut Vec<Action>) -> bool {
    let at = shell.browser.active_tab().map(|t| (t.id, t.nav));
    let kind = super::kind(&shell.settings);
    let mut found = None;
    for s in &mut shell.passwords.saves {
        if at.is_some_and(|a| a.0 == s.root) && s.is_open() && found.is_none() {
            // (From here on it goes with the page.)
            s.seen.get_or_insert((at.map_or(0, |a| a.1), ui.now));
            found = Some(s);
        } else {
            s.shown.hide();
        }
    }
    let Some(s) = found else { return false };
    let tk = ui.theme.tokens;
    let p = *ui.theme.p();
    let (bh, pad) = (tk.space.s8.max(tk.type_.title.line_height + tk.space.s2), tk.space.s3);
    let (title, body, small) = (tk.type_.title, tk.type_.body, tk.type_.label);
    let left = pad + tk.icon.size + tk.space.s3;
    let w = 420.0f32.min(area.w - tk.space.s4);
    let inner = w - left - pad;
    let b = tk.size.icon_button;
    let changes = matches!(s.offer, Some(Offer::Change(_)));
    let ask = match () {
        () if s.managers => "Keep passwords with",
        () if s.locked => "Unlock your passwords to keep this one",
        () if changes => "Change the password that is kept for",
        () => "Keep this password for",
    };
    let note = s.note.as_ref().map(|n| widgets::wrap(ui, &small, n, inner)).unwrap_or_default();
    let middle = if s.managers { 0.0 } else { title.line_height + body.line_height + note.len() as f32 * small.line_height };
    let below = if s.locked && !s.managers { bh + pad } else { 0.0 };
    let buttons = if s.managers { Kind::ALL.len() as f32 * (bh + tk.space.s1) } else { bh };
    let h = pad + title.line_height + middle + pad + below + buttons + pad;
    let r = Rect::new((area.center().x - w * 0.5).round(), area.y + tk.space.s2, w, h);
    if (r.x, r.y, r.h) != s.place {
        s.shown.hide();
        s.place = (r.x, r.y, r.h);
    }
    let ready = s.shown.draw(ui.now) && !s.busy;
    ui.quad(Quad::shadow(r.translate(0.0, 4.0), tk.radius.md, 16.0, p.shadow));
    ui.panel(r, p.bg_elevated, tk.radius.md, p.border_strong);
    ui.block(id("passwords.save"), r);
    let ir = Rect::new(r.x + pad, r.y + pad, tk.icon.size, title.line_height);
    ui.icon(Icon::Key, ir, p.text_primary, tk.icon.rest_opacity, p.bg_elevated);
    let mut y = r.y + pad;
    let mut line = |h: f32, less: f32| {
        y += h;
        Rect::new(r.x + left, y - h, inner - less, h)
    };
    ui.label(&body, ask, line(title.line_height, b), p.text_secondary, Align::Start, Some(p.bg_elevated));
    if !s.managers {
        let name = host(ui, &title, &s.origin, inner);
        ui.label(&title, &name, line(title.line_height, 0.0), p.text_primary, Align::Start, Some(p.bg_elevated));
        let what = format!("{}   {}", who(&s.username), dots(&s.password));
        ui.label(&body, &what, line(body.line_height, 0.0), p.text_secondary, Align::Start, Some(p.bg_elevated));
        for n in &note {
            ui.label(&small, n, line(small.line_height, 0.0), p.text_secondary, Align::Start, Some(p.bg_elevated));
        }
    }
    let number = s.number;
    let mut act = |a| actions.push(Action::Password(a));
    let close = Rect::new(r.right() - pad * 0.5 - b, r.y + pad * 0.5, b, b);
    if ui.icon_button(id(("passwords.close", number)), Icon::X, close, p.bg_elevated, true).clicked && ready {
        act(PasswordAction::NotNow(number));
    }
    y += pad;
    if s.managers {
        for (i, k) in Kind::ALL.into_iter().enumerate() {
            let br = Rect::new(r.x + left, y + i as f32 * (bh + tk.space.s1), inner, bh);
            if widgets::button(ui, id(("passwords.use", number, i)), br, k.title(), k == kind, true) && ready {
                act(PasswordAction::Use(k));
            }
        }
        ui.settle(r, ready);
        return true;
    }
    if s.locked {
        let fr = Rect::new(r.x + left, y, inner, bh);
        if let Some(m) = main_password(ui, id(("passwords.main", number)), fr, &mut s.unlock)
            && ready
        {
            act(PasswordAction::Save(number, Some(m)));
        }
        y += bh + pad;
    }
    let mut x = r.right() - pad;
    let keep = if changes { "Change" } else { "Keep" };
    let answers = [(keep, PasswordAction::Save(number, None)), ("Never here", PasswordAction::Never(number))];
    for (i, (label, a)) in answers.into_iter().enumerate() {
        if i == 0 && s.locked {
            continue;
        }
        let bw = widgets::button_width(ui, label);
        x -= bw;
        if widgets::button(ui, id(("passwords.answer", number, i)), Rect::new(x, y, bw, bh), label, i == 0, true) && ready {
            act(a);
        }
        x -= tk.space.s2;
    }
    let other = "Another manager…";
    let bw = widgets::button_width(ui, other);
    if x - bw >= r.x + pad
        && widgets::button(ui, id(("passwords.another", number)), Rect::new(r.x + pad, y, bw, bh), other, false, true)
        && ready
    {
        s.managers = true;
    }
    ui.settle(r, ready);
    true
}
