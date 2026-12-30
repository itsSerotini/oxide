//! The menu of a page, or of a link or picture in it: drawn by the browser, so a page can neither
//! see nor press what is in it.

use oxide_core::TabId;
use oxide_gfx::{Point, Quad, Rect};
use oxide_net::Url;

use crate::shell::{Action, Shell};
use crate::ui::{Align, Ui, id};

#[derive(Debug, Clone, PartialEq)]
pub enum MenuAction {
    OpenInTab(Url),
    Save(Url),
    /// The same, where the user says.
    SaveAs(Url),
    Copy(Url),
    SavePage,
    Reload,
    /// The picture and the page are kept on this computer, to be looked at later.
    LooksWrong,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PageMenu {
    pub tab: TabId,
    pub nav: u64,
    pub rows: Vec<(&'static str, MenuAction)>,
    pub at: Point,
    /// The row the keyboard or the pointer is on.
    pub hover: Option<usize>,
}

impl PageMenu {
    pub fn new(tab: TabId, nav: u64, link: Option<Url>, image: Option<Url>, at: Point) -> Self {
        use MenuAction::{Copy, LooksWrong, OpenInTab, Reload, Save, SaveAs, SavePage};
        let mut rows = Vec::new();
        if let Some(u) = link {
            rows.push(("Open Link in New Tab", OpenInTab(u.clone())));
            rows.push(("Save Link", Save(u.clone())));
            rows.push(("Save Link As…", SaveAs(u.clone())));
            rows.push(("Copy Link Address", Copy(u)));
        }
        if let Some(u) = image {
            rows.push(("Open Image in New Tab", OpenInTab(u.clone())));
            rows.push(("Save Image", Save(u.clone())));
            rows.push(("Save Image As…", SaveAs(u.clone())));
            rows.push(("Copy Image Address", Copy(u)));
        }
        if rows.is_empty() {
            rows.extend([("Reload Page", Reload), ("Save Page As…", SavePage), ("Looks Wrong Here", LooksWrong)]);
        }
        Self { tab, nav, rows, at, hover: None }
    }

    pub fn step(&mut self, by: i32) {
        let n = self.rows.len() as i32;
        self.hover = Some(self.hover.map_or(if by > 0 { 0 } else { n - 1 }, |h| (h as i32 + by).rem_euclid(n)) as usize);
    }

    pub fn choose(&self) -> Option<Action> {
        let (_, a) = self.rows.get(self.hover?)?;
        Some(Action::PageMenu { tab: self.tab, act: a.clone() })
    }
}

pub fn draw(ui: &mut Ui, shell: &mut Shell, w: f32, h: f32, actions: &mut Vec<Action>) {
    let Some(menu) = &shell.page_menu else { return };
    // The page went away: so does its menu.
    if shell.page_of(menu.tab).is_none_or(|(nav, _)| nav != menu.nav) {
        shell.page_menu = None;
        return;
    }
    let tk = ui.theme.tokens;
    let p = *ui.theme.p();
    let style = tk.type_.body;
    let (row_h, pad) = (tk.size.palette_row - tk.space.s2, tk.space.s1);
    let widest = menu.rows.iter().map(|r| ui.measure(&style, r.0).width).fold(0.0f32, f32::max);
    let (mw, mh) = ((widest + 2.0 * tk.space.s4 + 2.0 * pad).ceil(), menu.rows.len() as f32 * row_h + 2.0 * pad);
    let r = Rect::new(menu.at.x.min(w - mw).max(0.0).round(), menu.at.y.min(h - mh).max(0.0).round(), mw, mh);
    if ui.block(id("menu.scrim"), Rect::new(0.0, 0.0, w, h)).press_started || ui.input.scroll != 0.0 {
        shell.page_menu = None;
        return;
    }
    ui.quad(Quad::shadow(r.translate(0.0, 6.0), tk.radius.md, 16.0, p.shadow));
    ui.panel(r, p.bg_elevated, tk.radius.md, p.border_strong);
    ui.block(id("menu.panel"), r);
    let mut hover = menu.hover;
    for (i, (label, act)) in menu.rows.iter().enumerate() {
        let rr = Rect::new(r.x + pad, r.y + pad + i as f32 * row_h, r.w - 2.0 * pad, row_h);
        let resp = ui.interact(id(("menu.row", i)), rr, false);
        if resp.hovered && ui.input.mouse_moved {
            hover = Some(i);
        }
        if hover == Some(i) {
            ui.fill(rr, p.bg_hover, tk.radius.sm);
        }
        ui.label(&style, label, rr.inset_xy(tk.space.s3, 0.0), p.text_primary, Align::Start, None);
        if resp.clicked {
            actions.push(Action::PageMenu { tab: menu.tab, act: act.clone() });
        }
    }
    if let Some(m) = &mut shell.page_menu {
        m.hover = hover;
    }
}
