//! `oxide://passwords`: what Oxide's own store has, to be found, changed, copied and deleted,
//! and files with passwords that come in or go out.
//!
//! A password gets here only as the user opens its entry, after they have proved who they are;
//! and it is gone as soon as the page is.

use oxide_core::TabId;
use oxide_gfx::{Quad, Rect};
use oxide_pass::source::Kind;
use oxide_pass::store::{Fields, Id, Login};
use oxide_pass::{Origin, Secret};

use super::{BEYOND, Column, draw_link, keep_in_view};
use crate::icons::Icon;
use crate::passwords::PasswordAction;
use crate::passwords::hub::{Do, Lists, News, Preview};
use crate::shell::{Action, Shell};
use crate::text_field::{Options, text_field};
use crate::ui::{Align, Ui, id};

/// What a search shows at most.
const MOST: usize = 1000;

/// An entry as it is being written. Without a number it is a new one.
#[derive(Debug, Clone, Default)]
struct Form {
    id: Option<Id>,
    site: String,
    name: String,
    username: String,
    password: Secret,
    note: Secret,
    shown: bool,
    /// The address can't be one, or there is no password.
    refused: Option<&'static str>,
    start: bool,
}

/// What waits for a second yes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Sure {
    Delete(Id),
    Export,
    SetAside,
    Main,
}

#[derive(Debug, Default)]
pub struct PasswordsPage {
    lists: Option<Lists>,
    /// An answer is to come.
    pub busy: bool,
    query: String,
    form: Option<Form>,
    sure: Option<Sure>,
    /// This takes the main password first.
    prove: Option<Do>,
    typed: Secret,
    preview: Option<Preview>,
    /// A new main password, twice.
    main: Option<[Secret; 2]>,
    note: Option<String>,
    drawn: bool,
    focus: Option<crate::ui::Id>,
}

impl PasswordsPage {
    #[cfg(test)]
    pub fn preview(&self) -> Option<&crate::passwords::hub::Preview> {
        self.preview.as_ref()
    }

    #[cfg(test)]
    pub fn lists(&self) -> Option<&Lists> {
        self.lists.as_ref()
    }

    /// What there is may be something else now.
    pub fn stale(&mut self) {
        self.lists = None;
    }

    /// Whoever leaves the page leaves nothing of it.
    pub fn end_frame(&mut self) {
        if !std::mem::take(&mut self.drawn)
            && (self.lists.is_some() || self.form.is_some() || self.preview.is_some() || self.main.is_some())
        {
            *self = Self { busy: self.busy, ..Self::default() };
        }
    }

    pub fn hear(&mut self, news: News, lists: Option<Lists>) {
        self.busy = false;
        if lists.is_some() {
            self.lists = lists;
        }
        match news {
            News::Nothing => {}
            News::Shown(id, f) => {
                (self.sure, self.main, self.note) = (None, None, None);
                self.form = Some(Form {
                    id: Some(id),
                    site: f.origin.to_string(),
                    name: f.name,
                    username: f.username,
                    password: f.password,
                    note: f.note,
                    ..Form::default()
                });
            }
            News::Copied(_) => self.note = Some("Copied. It leaves the clipboard again in a minute.".into()),
            News::Prove(what) => self.prove = Some(what),
            News::Said(s) => self.note = Some(s),
            News::Preview(p) => (self.preview, self.note) = (Some(p), None),
            News::MayExport | News::Cleared(true) | News::NoProof => {}
            News::StillProof(s) => self.note = Some(format!("Oxide goes on asking who you are. {s}")),
            News::Cleared(false) => {
                self.note =
                    Some("Your passwords are locked, so none was deleted. Unlock them, and clear them again; or clear all of them.".into());
            }
        }
    }

    pub fn say(&mut self, s: String) {
        self.note = Some(s);
    }

    /// Where a search takes the user: to that field.
    fn found(&self, all: &[Login]) -> Vec<usize> {
        let words: Vec<String> = self.query.split_whitespace().map(str::to_lowercase).collect();
        let has = |l: &Login| {
            let text = format!("{} {} {}", l.origin, l.username, l.name).to_lowercase();
            words.iter().all(|w| text.contains(w))
        };
        all.iter().enumerate().filter(|(_, l)| has(l)).map(|(i, _)| i).take(MOST).collect()
    }
}

pub fn draw(ui: &mut Ui, shell: &mut Shell, tab: TabId, frame: Rect, scroll: f32, actions: &mut Vec<Action>) -> f32 {
    let find = shell.takes_search(tab);
    let mut st = std::mem::take(&mut shell.passwords_page);
    st.drawn = true;
    let tk = ui.theme.tokens;
    let p = *ui.theme.p();
    let mut todo = Vec::new();
    if st.lists.is_none() && !st.busy {
        todo.push(Do::Load);
    }
    let mut col = Column::of(ui, frame, scroll);
    let top = col.y - tk.space.s8;
    let before = st.query.clone();
    col.head(ui, "Passwords", |ui, r| {
        let key = id("passwords.search");
        if find {
            (ui.state.focus, ui.state.focus_visible) = (Some(key), false);
        }
        if let Some(t) = text_field(ui, key, r, &before, Options { hint: "Search passwords", ..Options::default() }).changed {
            st.query = t;
        }
    });
    let kind = crate::passwords::kind(&shell.settings);
    if kind != Kind::Oxide {
        let text = match kind {
            Kind::None => "Oxide keeps and fills no passwords now. What is here stays, and isn't offered in pages.".into(),
            k => format!("Pages get their passwords from {} now. What is here stays, and isn't offered in pages.", k.title()),
        };
        col.text(ui, &tk.type_.body, &text, p.text_secondary);
        col.y += tk.space.s3;
    }
    // (Taken out, and put back below: what is drawn may change the rest.)
    if let Some(l) = st.lists.take() {
        if let Some(why) = &l.broken {
            broken(ui, &mut st, &mut col, why, &mut todo);
        } else if l.locked {
            locked(ui, &mut st, &mut col, &mut todo);
        } else {
            entries(ui, shell, &mut st, &mut col, &l, frame, &mut todo);
        }
        st.lists = Some(l);
    } else {
        note(ui, &st, &mut col);
    }
    if before != st.query {
        st.sure = None;
        shell.page_scroll.insert(tab, 0.0);
        shell.scroll_jumps.insert(tab);
        ui.wants_redraw = true;
    } else if let Some(to) = keep_in_view(ui, &mut st.focus, frame, scroll) {
        shell.page_scroll.insert(tab, to);
        ui.wants_redraw = true;
    }
    // (One at a time: whatever the user does while something is being done waits for them.)
    actions.extend(todo.into_iter().filter(|_| !st.busy).take(1).map(|d| Action::Password(PasswordAction::Page(d))));
    shell.passwords_page = st;
    col.y - top + 2.0 * tk.space.s8
}

fn note(ui: &mut Ui, st: &PasswordsPage, col: &mut Column) {
    let tk = ui.theme.tokens;
    if let Some(n) = &st.note {
        col.y += tk.space.s3;
        col.text(ui, &tk.type_.body, n, ui.theme.p().text_secondary);
    }
}

fn many(n: usize, one: &str, more: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { more })
}

/// A card in the column, drawn by `inside`. (How high it is, is known from the last picture.)
fn card(ui: &mut Ui, col: &mut Column, key: &str, inside: impl FnOnce(&mut Ui, &mut Column)) {
    let tk = ui.theme.tokens;
    let pad = tk.space.s4;
    col.y += tk.space.s3;
    let k = id(("passwords.card", key));
    let h = ui.state.heights.get(&k).copied().unwrap_or(0.0);
    let r = Rect::new(col.x, col.y, col.w, h);
    if h > 0.0 {
        let p = *ui.theme.p();
        ui.quad(Quad::rect(r, p.bg_surface).radius(tk.radius.md).border(tk.size.hairline, p.border));
    }
    let mut inner = Column { x: r.x + pad, y: r.y + pad, w: r.w - 2.0 * pad };
    inside(ui, &mut inner);
    let now = inner.y + pad - r.y;
    if now != h {
        ui.state.heights.insert(k, now);
        ui.wants_redraw = true;
    }
    col.y += now + tk.space.s2;
}

/// A field with its name over it. Returns whether Enter was pressed.
fn field(ui: &mut Ui, col: &mut Column, key: crate::ui::Id, label: &str, text: &mut String, o: Options<'_>, start: bool) -> bool {
    let tk = ui.theme.tokens;
    if start {
        (ui.state.focus, ui.state.focus_visible) = (Some(key), true);
    }
    col.text(ui, &tk.type_.meta, label, ui.theme.p().text_secondary);
    let h = if o.lines { tk.type_.body.line_height * 3.0 + tk.space.s4 } else { tk.size.omnibox };
    let out = text_field(ui, key, Rect::new(col.x, col.y, col.w, h), text, o);
    if let Some(t) = out.changed {
        *text = t;
    }
    col.y += h + tk.space.s2;
    out.entered
}

fn secret(ui: &mut Ui, col: &mut Column, key: crate::ui::Id, label: &str, text: &mut Secret, o: Options<'_>, start: bool) -> bool {
    let mut t = text.show().to_string();
    let entered = field(ui, col, key, label, &mut t, Options { seen: !o.secret, ..o }, start);
    *text = Secret::new(t);
    entered
}

fn broken(ui: &mut Ui, st: &mut PasswordsPage, col: &mut Column, why: &str, todo: &mut Vec<Do>) {
    let tk = ui.theme.tokens;
    let p = *ui.theme.p();
    card(ui, col, "broken", |ui, col| {
        col.text(ui, &tk.type_.body, why, p.text_primary);
        let more = "You can put the file aside: it gets another name and stays in the folder, and Oxide starts a new one.";
        col.text(ui, &tk.type_.body, more, p.text_secondary);
        col.y += tk.space.s3;
        let label = if st.sure == Some(Sure::SetAside) { "Yes, put it aside" } else { "Put the file aside" };
        match col.buttons(ui, "passwords.broken", &[(label, false, true), ("Try again", false, true)]) {
            Some(0) if st.sure == Some(Sure::SetAside) => {
                st.sure = None;
                todo.push(Do::SetAside);
            }
            Some(0) => st.sure = Some(Sure::SetAside),
            Some(_) => todo.push(Do::Load),
            None => {}
        }
    });
    note(ui, st, col);
}

fn locked(ui: &mut Ui, st: &mut PasswordsPage, col: &mut Column, todo: &mut Vec<Do>) {
    let tk = ui.theme.tokens;
    let p = *ui.theme.p();
    card(ui, col, "locked", |ui, col| {
        col.text(ui, &tk.type_.body, "Your passwords are locked with your main password.", p.text_primary);
        col.y += tk.space.s2;
        let o = Options { secret: true, ..Options::default() };
        let go = secret(ui, col, id("passwords.page.unlock"), "Main password", &mut st.typed, o, false);
        let b = col.buttons(ui, "passwords.unlock.do", &[("Unlock", true, !st.typed.is_empty() && !st.busy)]);
        if (go || b.is_some()) && !st.typed.is_empty() {
            todo.push(Do::Unlock(std::mem::take(&mut st.typed)));
            st.note = None;
            leave(ui);
        }
    });
    note(ui, st, col);
}

/// The keyboard goes back to the page.
fn leave(ui: &mut Ui) {
    (ui.state.focus, ui.state.focus_visible) = (None, false);
    ui.wants_redraw = true;
}

fn entries(ui: &mut Ui, shell: &mut Shell, st: &mut PasswordsPage, col: &mut Column, l: &Lists, frame: Rect, todo: &mut Vec<Do>) {
    let tk = ui.theme.tokens;
    let p = *ui.theme.p();
    let some = !l.logins.is_empty();
    let main = if l.main { "Main password…" } else { "Set a main password…" };
    let all = [("Add…", false, true), ("Import…", false, true), ("Export…", false, some), (main, false, true), ("Lock", false, l.main)];
    match col.buttons(ui, "passwords.do", &all[..if l.main { 5 } else { 4 }]) {
        Some(0) => st.form = Some(Form { start: true, ..Form::default() }),
        Some(1) => todo.push(Do::PickImport),
        Some(2) => st.sure = Some(Sure::Export),
        Some(3) => (st.main, st.sure) = (Some(Default::default()), None),
        Some(_) => todo.push(Do::Lock),
        None => {}
    }
    note(ui, st, col);
    cards(ui, st, col, l, todo);
    if st.form.as_ref().is_some_and(|f| f.id.is_none()) {
        form(ui, st, col, todo);
    }

    col.y += tk.space.s4;
    ui.hairline_h(col.x, col.y, col.w, p.border);
    col.y += tk.space.s1;
    if l.bad > 0 {
        let text = format!("{} of the entries can't be read: something else has changed them. They were left as they are.", l.bad);
        col.text(ui, &tk.type_.body, &text, p.danger);
    }
    let found = st.found(&l.logins);
    if found.is_empty() {
        col.y += tk.space.s6;
        let text = match some {
            true => "Nothing found.",
            false => "No passwords yet. Oxide asks whether to keep one after you have signed in somewhere.",
        };
        col.text(ui, &tk.type_.body, text, p.text_secondary);
    }
    let seen = (frame.y - BEYOND, frame.bottom() + BEYOND);
    for i in found.iter().copied() {
        let e = &l.logins[i];
        if st.form.as_ref().is_some_and(|f| f.id == Some(e.id)) {
            form(ui, st, col, todo);
            continue;
        }
        let r = Rect::new(col.x, col.y, col.w, tk.size.palette_row);
        col.y += r.h;
        if r.bottom() >= seen.0 && r.y <= seen.1 {
            row(ui, shell, st, e, r, todo);
        }
    }
    if found.len() == MOST {
        col.text(ui, &tk.type_.body, "There may be more: another word narrows it down.", p.text_secondary);
    }

    if !l.nevers.is_empty() && st.query.trim().is_empty() {
        col.y += tk.space.s8;
        col.text(ui, &tk.type_.title, "Never asked about", p.text_primary);
        for (nid, o) in &l.nevers {
            let r = Rect::new(col.x, col.y, col.w, tk.size.palette_row);
            col.y += r.h;
            let b = tk.size.icon_button;
            draw_link(ui, Rect::new(r.x, r.y, r.w - b, r.h), &o.to_string(), o.host(), p.bg_canvas);
            let br = Rect::new(r.right() - b, (r.center().y - b * 0.5).round(), b, b);
            let resp = ui.icon_button(id(("passwords.never", nid)), Icon::X, br, p.bg_canvas, true);
            if resp.hovered || resp.focused {
                shell.tip = Some(("Ask again".into(), None, br));
            }
            if resp.clicked {
                todo.push(Do::Delete(*nid));
            }
        }
    }
    if l.linked {
        col.y += tk.space.s8;
        col.text(ui, &tk.type_.title, "KeePassXC", p.text_primary);
        col.y += tk.space.s2;
        if col.buttons(ui, "passwords.link", &[("End the connection with KeePassXC", false, true)]).is_some() {
            todo.push(Do::Unlink);
        }
    }
}

/// What asks for something, or for a second yes.
fn cards(ui: &mut Ui, st: &mut PasswordsPage, col: &mut Column, l: &Lists, todo: &mut Vec<Do>) {
    let tk = ui.theme.tokens;
    let p = *ui.theme.p();
    let masked = Options { secret: true, ..Options::default() };
    if let Some(what) = st.prove.take() {
        let (mut go, mut done) = (false, false);
        card(ui, col, "prove", |ui, col| {
            go = secret(ui, col, id("passwords.page.prove"), "Your main password, to go on", &mut st.typed, masked, false);
            match col.buttons(ui, "passwords.prove.do", &[("Go on", true, !st.typed.is_empty()), ("Cancel", false, true)]) {
                Some(0) => go = true,
                Some(_) => done = true,
                None => {}
            }
        });
        if go && !st.typed.is_empty() {
            todo.push(what.proven(std::mem::take(&mut st.typed)));
            st.note = None;
            leave(ui);
        } else if done {
            st.typed = Secret::default();
            leave(ui);
        } else {
            st.prove = Some(what);
        }
    }
    if let Some(v) = st.preview.take() {
        let mut answer = None;
        card(ui, col, "preview", |ui, col| {
            let mut sites: Vec<String> = v.all.iter().map(|f| f.origin.site()).collect();
            sites.sort();
            sites.dedup();
            let (n, of) = (v.all.len(), sites.len());
            let rest = if of > 12 { format!(" and {} more", of - 12) } else { String::new() };
            sites.truncate(12);
            let head = match n {
                0 => "This file has no password for a page.".into(),
                1 => format!("This file has 1 password, for {}.", sites.join("")),
                _ => format!("This file has {n} passwords for {}: {}{rest}.", many(of, "site", "sites"), sites.join(", ")),
            };
            col.text(ui, &tk.type_.body, &head, p.text_primary);
            let mut more = Vec::new();
            if v.empty > 0 {
                more.push(format!("{} no password.", many(v.empty, "line has", "lines have")));
            }
            if v.left_out > 0 {
                more.push(format!("{} left out: no address of the web, or too long.", many(v.left_out, "is", "are")));
            }
            if v.codes > 0 {
                more.push({
                    let some = many(v.codes, "entry has", "entries have");
                    format!("{some} one-time codes, which Oxide can't make: keep those in another app.")
                });
            }
            if v.cut > 0 {
                more.push(format!("{} a note that is too long, and is cut.", many(v.cut, "entry has", "entries have")));
            }
            if v.more {
                more.push("The file has more than can come in at once.".into());
            }
            if !more.is_empty() {
                col.text(ui, &tk.type_.body, &more.join(" "), p.text_secondary);
            }
            col.y += tk.space.s3;
            answer = col.buttons(ui, "passwords.preview.do", &[("Bring them in", true, n > 0), ("Cancel", false, true)]);
        });
        match answer {
            Some(0) => todo.push(Do::Import(v.all.clone(), v.is_partial())),
            Some(_) => ui.wants_redraw = true,
            None => st.preview = Some(v),
        }
    }
    if st.sure == Some(Sure::Export) {
        card(ui, col, "export", |ui, col| {
            let text = "The file will have all your passwords as plain text. Anyone who gets it can read them, and so can every \
                        program of yours. Delete it as soon as you have used it.";
            col.text(ui, &tk.type_.body, text, p.text_primary);
            let how = "Google Password Manager, Chrome and most others can read it.";
            col.text(ui, &tk.type_.body, how, p.text_secondary);
            col.y += tk.space.s3;
            match col.buttons(ui, "passwords.export.do", &[("Export them", false, true), ("Cancel", false, true)]) {
                Some(0) => {
                    st.sure = None;
                    todo.push(Do::Export(None));
                }
                Some(_) => st.sure = None,
                None => {}
            }
        });
    }
    if let Some(mut two) = st.main.take() {
        let mut done = false;
        card(ui, col, "main", |ui, col| {
            let text = "With a main password only that password opens this list, and Oxide asks for it after a while. If you forget \
                        it, your passwords are lost: nobody can open them again, and Oxide can't help.";
            col.text(ui, &tk.type_.body, text, p.text_primary);
            col.y += tk.space.s2;
            secret(ui, col, id("passwords.main.a"), "New main password", &mut two[0], masked, false);
            secret(ui, col, id("passwords.main.b"), "The same again", &mut two[1], masked, false);
            let same = two[0] == two[1];
            let n = two[0].show().chars().count();
            let hint = match () {
                () if n > 0 && n < 12 => "That is short: whoever gets the file could guess it. A few random words are better.",
                () if !same && !two[1].is_empty() => "The two aren't the same yet.",
                () => "",
            };
            if !hint.is_empty() {
                col.text(ui, &tk.type_.meta, hint, p.danger);
                col.y += tk.space.s2;
            }
            let remove = if st.sure == Some(Sure::Main) { "Yes, remove it" } else { "Remove the main password" };
            let all = [("Set it", true, n > 0 && same), ("Cancel", false, true), (remove, false, true)];
            match col.buttons(ui, "passwords.main.do", &all[..if l.main { 3 } else { 2 }]) {
                Some(0) => {
                    todo.push(Do::SetMain(Some(two[0].clone()), None));
                    done = true;
                }
                Some(1) => done = true,
                Some(_) if st.sure == Some(Sure::Main) => {
                    todo.push(Do::SetMain(None, None));
                    done = true;
                }
                Some(_) => st.sure = Some(Sure::Main),
                None => {}
            }
        });
        if done {
            st.sure = None;
            leave(ui);
        } else {
            st.main = Some(two);
        }
    }
}

fn row(ui: &mut Ui, shell: &mut Shell, st: &mut PasswordsPage, e: &Login, r: Rect, todo: &mut Vec<Do>) {
    let tk = ui.theme.tokens;
    let p = *ui.theme.p();
    let resp = ui.interact(id(("passwords.entry", e.id)), r, true);
    let fill = p.bg_canvas.mix(p.bg_hover, resp.hover_t);
    ui.fill(r, fill, tk.radius.sm);
    if resp.clicked {
        todo.push(Do::Show(e.id, None));
    }
    let ib = tk.size.icon_button;
    let mut x = r.right() - tk.space.s1;
    let mut button = |ui: &mut Ui, what: &str, icon, tip: &str| {
        x -= ib;
        let br = Rect::new(x, (r.center().y - ib * 0.5).round(), ib, ib);
        let resp = ui.icon_button(id(("passwords", what, e.id)), icon, br, fill, true);
        if resp.hovered || resp.focused {
            shell.tip = Some((tip.into(), None, br));
        }
        resp.clicked
    };
    if button(ui, "open", Icon::Eye, "Show or change") {
        todo.push(Do::Show(e.id, None));
    }
    if button(ui, "copy", Icon::Copy, "Copy the password") {
        st.note = None;
        todo.push(Do::Copy(e.id, None));
    }
    let left = r.x + tk.space.s2;
    let mut room = Rect::new(left, r.y, (x - tk.space.s2 - left).max(0.0), r.h);
    if !e.username.is_empty() {
        let w = room.w * 0.4;
        let ur = Rect::new(room.right() - w, r.y, w, r.h);
        ui.label(&tk.type_.body, &e.username, ur, p.text_secondary, Align::Start, Some(fill));
        room.w -= w + tk.space.s3;
    }
    let whole = e.origin.to_string();
    let title = if e.name.is_empty() { whole.strip_prefix("https://").unwrap_or(&whole) } else { &e.name };
    draw_link(ui, room, &whole, title, fill);
    if resp.focused {
        ui.focus_ring(r, tk.radius.sm);
    }
}

/// An entry with all it has, to be read and changed.
fn form(ui: &mut Ui, st: &mut PasswordsPage, col: &mut Column, todo: &mut Vec<Do>) {
    let tk = ui.theme.tokens;
    let p = *ui.theme.p();
    let Some(mut f) = st.form.take() else { return };
    let mut done = false;
    card(ui, col, "form", |ui, col| {
        let key = |what: &str| id(("passwords.form", what, f.id));
        let keys = ["site", "user", "password", "name", "note"].map(key);
        let start = std::mem::take(&mut f.start);
        let old = (f.site.clone(), f.password.clone());
        let mut save =
            field(ui, col, keys[0], "Site", &mut f.site, Options { hint: "example.com", mono: true, ..Options::default() }, start);
        save |= field(ui, col, keys[1], "User name", &mut f.username, Options::default(), false);
        let o = Options { mono: true, secret: !f.shown, ..Options::default() };
        save |= secret(ui, col, keys[2], "Password", &mut f.password, o, false);
        save |= field(ui, col, keys[3], "What you call it", &mut f.name, Options::default(), false);
        secret(ui, col, keys[4], "Note", &mut f.note, Options { lines: true, ..Options::default() }, false);
        if old != (f.site.clone(), f.password.clone()) {
            f.refused = None;
        }
        if let Some(why) = f.refused {
            col.text(ui, &tk.type_.meta, why, p.danger);
            col.y += tk.space.s2;
        }
        let delete = if f.id.is_some() && st.sure == f.id.map(Sure::Delete) { "Yes, delete it" } else { "Delete" };
        let show = if f.shown { "Hide the password" } else { "Show the password" };
        let all = [
            ("Save", true, !st.busy),
            ("Close", false, true),
            (show, false, !f.password.is_empty()),
            ("Copy the user name", false, !f.username.is_empty()),
            (delete, false, true),
        ];
        match col.buttons(ui, "passwords.form.do", &all[..if f.id.is_some() { 5 } else { 4 }]) {
            Some(0) => save = true,
            Some(1) => done = true,
            Some(2) => f.shown = !f.shown,
            Some(3) => ui.state.copied = Some(f.username.clone()),
            Some(_) => match f.id {
                Some(id) if st.sure == Some(Sure::Delete(id)) => {
                    todo.push(Do::Delete(id));
                    done = true;
                }
                id => st.sure = id.map(Sure::Delete),
            },
            None => {}
        }
        if save && !done {
            match Origin::parse(&f.site) {
                None => f.refused = Some("This can't be the address of a site."),
                Some(_) if f.password.is_empty() => f.refused = Some("There is no password."),
                Some(origin) => {
                    let name = f.name.trim().to_string();
                    let to = Fields { origin, username: f.username.clone(), password: f.password.clone(), note: f.note.clone(), name };
                    todo.push(f.id.map_or_else(|| Do::Add(to.clone()), |id| Do::Edit(id, to.clone())));
                    done = true;
                }
            }
        }
    });
    if done {
        st.sure = None;
        leave(ui);
    } else {
        st.form = Some(f);
    }
}
