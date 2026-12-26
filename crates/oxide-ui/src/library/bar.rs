//! The bar with bookmarks over the page, and the lists that its folders open.

use oxide_core::bookmarks::{BAR, Bookmarks, Mark};
use oxide_gfx::{Point, Quad, Rect};

use super::{go, opens, wants_menu};
use crate::chrome::favicon;
use crate::icons::Icon;
use crate::shell::{Action, Shell};
use crate::ui::{Align, Ui, id};

/// The widest a bookmark is on the bar.
const WIDEST: f32 = 168.0;
const MENU_W: f32 = 300.0;

/// The list of a folder.
#[derive(Debug, Clone, PartialEq)]
pub struct Menu {
    folder: i64,
    /// So many of the bar are on it, and not in the list.
    skip: usize,
    /// Where it hangs.
    at: Point,
    /// The row the keyboard or the pointer is on.
    hover: Option<usize>,
    scroll: f32,
    /// Its row for the folder around it, for one that was opened in a list.
    back: Vec<(i64, usize)>,
    /// The keyboard went to the row, which is to be in view.
    follow: bool,
}

impl Menu {
    fn rows<'a>(&self, b: &'a Bookmarks) -> Vec<&'a Mark> {
        b.in_folder(self.folder).skip(self.skip).collect()
    }

    pub fn step(&mut self, b: &Bookmarks, by: i32) {
        let n = self.rows(b).len() as i32;
        if n > 0 {
            self.hover = Some(self.hover.map_or(if by > 0 { 0 } else { n - 1 }, |h| (h as i32 + by).rem_euclid(n)) as usize);
            self.follow = true;
        }
    }

    fn enter(&mut self, folder: i64) {
        self.back.push((self.folder, self.skip));
        (self.folder, self.skip, self.hover, self.scroll) = (folder, 0, None, 0.0);
    }

    /// Back to the folder around it. False if there is none in this list.
    pub fn leave(&mut self) -> bool {
        let Some((folder, skip)) = self.back.pop() else { return false };
        (self.folder, self.skip, self.hover, self.scroll) = (folder, skip, None, 0.0);
        true
    }

    /// Opens what the row is of. `only_folders`: nothing else is.
    pub fn choose(&mut self, b: &Bookmarks, only_folders: bool, new_tab: bool) -> Option<Action> {
        let rows = self.rows(b);
        let m = rows.get(self.hover?)?;
        match &m.url {
            Some(u) => (!only_folders).then(|| go(u, new_tab)),
            None => {
                let folder = m.id;
                self.enter(folder);
                self.hover = Some(0);
                None
            }
        }
    }
}

/// How high the bar is.
pub fn height(ui: &mut Ui, shell: &Shell) -> f32 {
    let tk = ui.theme.tokens;
    let on = shell.settings.bool("layout.bookmarks") && !shell.zen;
    let t = ui.animate(id("bookmarks.bar"), if on { 1.0 } else { 0.0 }, tk.motion.base);
    (tk.size.tab * t).round()
}

pub fn draw(ui: &mut Ui, shell: &mut Shell, r: Rect, actions: &mut Vec<Action>) {
    let tk = ui.theme.tokens;
    let p = *ui.theme.p();
    let bg = p.bg_sidebar;
    let prev = ui.push_clip(r);
    ui.fill(r, bg, 0.0);
    ui.drag_region(r);
    let gap = tk.space.s1;
    let h = tk.size.icon_button;
    let y = r.bottom() - h - ((tk.size.tab - h) * 0.5).round();
    let style = tk.type_.meta;
    let end = r.right() - tk.space.s2;
    let mut x = r.x + tk.space.s2;
    let marks = std::mem::take(&mut shell.browser.bookmarks);
    let n = marks.in_folder(BAR).count();
    if n == 0 {
        ui.label(
            &style,
            "Bookmarks you put in the folder “Bookmarks bar” are shown here.",
            Rect::new(x + gap, y, end - x, h),
            p.text_tertiary,
            Align::Start,
            Some(bg),
        );
    }
    let mut shown = 0;
    for m in marks.in_folder(BAR) {
        let pic = tk.icon.size;
        let tw = ui.measure(&style, &m.title).width.ceil();
        let w = (pic + 3.0 * tk.space.s2 + tw).min(WIDEST);
        // (The button for the rest needs its place, if there is a rest.)
        let room = if shown + 1 == n { end } else { end - h - gap };
        if x + w > room {
            break;
        }
        let ir = Rect::new(x, y, w, h);
        x += w + gap;
        shown += 1;
        let resp = ui.interact(id(("bar", m.id)), ir, true);
        let open = shell.bar_menu.as_ref().is_some_and(|b| b.folder == m.id || b.back.first().is_some_and(|f| f.0 == m.id));
        let fill = bg.mix(ui.theme.interactive_fill(bg, 1.0, resp.press_t), if open { 1.0 } else { resp.hover_t });
        ui.fill(ir, fill, tk.radius.sm);
        let pr = Rect::new(ir.x + tk.space.s2, (ir.center().y - pic * 0.5).round(), pic, pic);
        match &m.url {
            Some(u) => favicon(ui, u, pr, fill, 1.0),
            None => ui.icon(Icon::Folder, pr, p.text_secondary, 1.0, fill),
        }
        let tx = pr.right() + tk.space.s2;
        ui.label(&style, &m.title, Rect::new(tx, ir.y, ir.right() - tk.space.s2 - tx, h), p.text_primary, Align::Start, Some(fill));
        if resp.focused {
            ui.focus_ring(ir, tk.radius.sm);
        }
        if wants_menu(ui, &resp) {
            actions.push(Action::EditMark(m.id));
        } else if let Some(new) = opens(ui, &resp) {
            match &m.url {
                Some(u) => actions.push(go(u, new)),
                None => shell.bar_menu = Some(menu(m.id, 0, ir)),
            }
        } else if resp.hovered || resp.focused {
            let tip =
                m.url.as_deref().map_or_else(|| m.title.clone(), |u| format!("{} · {}", cut(&m.title), cut(&oxide_core::shown_url(u))));
            shell.tip = Some((tip, None, ir));
        }
    }
    if shown < n {
        let br = Rect::new(end - h, y, h, h);
        if ui.icon_button(id("bar.more"), Icon::ChevronDown, br, bg, true).clicked {
            shell.bar_menu = Some(menu(BAR, shown, br));
        }
    }
    shell.browser.bookmarks = marks;
    ui.restore_clip(prev);
}

fn cut(s: &str) -> String {
    let mut out: String = s.chars().take(60).collect();
    if out.len() < s.len() {
        out.push('…');
    }
    out
}

fn menu(folder: i64, skip: usize, under: Rect) -> Menu {
    Menu { folder, skip, at: Point::new(under.x, under.bottom() + 2.0), hover: None, scroll: 0.0, back: Vec::new(), follow: false }
}

/// The open list, if there is one.
pub fn draw_menu(ui: &mut Ui, shell: &mut Shell, w: f32, h: f32, actions: &mut Vec<Action>) {
    let Some(mut m) = shell.bar_menu.take() else { return };
    let marks = std::mem::take(&mut shell.browser.bookmarks);
    let keep = marks.is_folder(m.folder) && list(ui, shell, &marks, &mut m, (w, h), actions);
    shell.browser.bookmarks = marks;
    if keep {
        shell.bar_menu = Some(m);
    } else {
        ui.wants_redraw = true;
    }
}

/// Draws it. Returns whether it stays open.
fn list(ui: &mut Ui, shell: &mut Shell, marks: &Bookmarks, m: &mut Menu, (w, h): (f32, f32), actions: &mut Vec<Action>) -> bool {
    let tk = ui.theme.tokens;
    let p = *ui.theme.p();
    let bg = p.bg_elevated;
    let (row_h, pad) = (tk.size.tab, tk.space.s1);
    let rows = m.rows(marks);
    let head = if m.back.is_empty() { 0.0 } else { row_h };
    let all = rows.len().max(1) as f32 * row_h;
    let mw = MENU_W.min(w);
    let y = m.at.y.min((h - row_h * 3.0).max(0.0));
    let body = all.min((h - y - tk.space.s4 - head - 2.0 * pad).max(row_h));
    let r = Rect::new(m.at.x.min(w - mw).max(0.0).round(), y, mw, head + body + 2.0 * pad);
    if ui.block(id("bar.scrim"), Rect::new(0.0, 0.0, w, h)).press_started {
        return false;
    }
    shell.over.push(Rect::new(0.0, 0.0, w, h));
    ui.quad(Quad::shadow(r.translate(0.0, 6.0), tk.radius.md, 16.0, p.shadow));
    ui.panel(r, bg, tk.radius.md, p.border_strong);
    ui.block(id("bar.panel"), r);
    if !m.back.is_empty() {
        let hr = Rect::new(r.x + pad, r.y + pad, r.w - 2.0 * pad, row_h);
        let resp = ui.interact(id("bar.back"), hr, false);
        ui.fill(hr, p.bg_hover.fade(resp.hover_t), tk.radius.sm);
        ui.icon(Icon::ArrowLeft, Rect::new(hr.x + tk.space.s2, hr.y, tk.icon.size, hr.h), p.text_secondary, 1.0, bg);
        let tx = hr.x + tk.space.s4 + tk.icon.size;
        ui.label(&tk.type_.title, marks.name(m.folder), Rect::new(tx, hr.y, hr.right() - tx, hr.h), p.text_primary, Align::Start, Some(bg));
        if resp.clicked {
            m.leave();
            ui.wants_redraw = true;
            return true;
        }
    }
    let view = Rect::new(r.x + pad, r.y + pad + head, r.w - 2.0 * pad, body);
    if ui.input.mouse.is_some_and(|at| r.contains(at)) {
        m.scroll += ui.input.scroll;
    }
    if let (true, Some(i)) = (std::mem::take(&mut m.follow), m.hover) {
        let top = i as f32 * row_h;
        m.scroll = m.scroll.max(top + row_h - body).min(top);
    }
    m.scroll = m.scroll.clamp(0.0, (all - body).max(0.0));
    let prev = ui.push_clip(view);
    if rows.is_empty() {
        ui.label(&tk.type_.body, "Nothing is in this folder yet.", view.inset_xy(tk.space.s2, 0.0), p.text_tertiary, Align::Start, None);
    }
    let first = (m.scroll / row_h) as usize;
    let mut enter = None;
    let mut stays = true;
    for (i, mark) in rows.iter().enumerate().skip(first).take((body / row_h) as usize + 2) {
        let rr = Rect::new(view.x, view.y + i as f32 * row_h - m.scroll, view.w, row_h);
        let resp = ui.interact(id(("bar.row", mark.id)), rr, false);
        if resp.hovered && ui.input.mouse_moved {
            m.hover = Some(i);
        }
        let fill = if m.hover == Some(i) { bg.mix(p.bg_hover, 1.0) } else { bg };
        if m.hover == Some(i) {
            ui.fill(rr, fill, tk.radius.sm);
        }
        let pic = Rect::new(rr.x + tk.space.s2, (rr.center().y - tk.icon.size * 0.5).round(), tk.icon.size, tk.icon.size);
        let mut end = rr.right() - tk.space.s2;
        match &mark.url {
            Some(u) => favicon(ui, u, pic, fill, 1.0),
            None => {
                ui.icon(Icon::Folder, pic, p.text_secondary, 1.0, fill);
                end -= tk.icon.size;
                ui.icon(Icon::ChevronRight, Rect::new(end, rr.y, tk.icon.size, rr.h), p.text_tertiary, 1.0, fill);
            }
        }
        let tx = pic.right() + tk.space.s2;
        ui.label(&tk.type_.body, &mark.title, Rect::new(tx, rr.y, (end - tx).max(0.0), rr.h), p.text_primary, Align::Start, Some(fill));
        if wants_menu(ui, &resp) {
            actions.push(Action::EditMark(mark.id));
            stays = false;
        } else if let Some(new) = opens(ui, &resp) {
            match &mark.url {
                Some(u) => {
                    actions.push(go(u, new));
                    stays = false;
                }
                None => enter = Some(mark.id),
            }
        }
    }
    ui.restore_clip(prev);
    if all > body {
        let th = (body / all * body).max(tk.space.s6);
        let ty = view.y + m.scroll / (all - body) * (body - th);
        ui.fill(Rect::new(r.right() - tk.space.s1, ty, 3.0, th), p.text_tertiary.fade(0.35), tk.radius.full);
    }
    if let Some(folder) = enter {
        m.enter(folder);
        ui.wants_redraw = true;
    }
    stays
}
