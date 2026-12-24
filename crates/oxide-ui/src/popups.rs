//! Tabs that pages wanted to open without the user having clicked for them: a bar says so,
//! and the user can open them, or let the site do it from now on.

use oxide_core::TabId;
use oxide_gfx::{Quad, Rect};

use crate::icons::Icon;
use crate::shell::{Action, Shell};
use crate::ui::{Align, Ui, id};
use crate::widgets;

/// The most a page is remembered with.
const MOST: usize = 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PopupAction {
    /// Open what was blocked.
    Open(TabId),
    /// The same, and nothing of that site is blocked from now on.
    Allow(TabId),
    Close(TabId),
}

/// What a tab's page (or a frame in it) wanted to open.
#[derive(Debug, Clone)]
pub struct Blocked {
    /// The tab, and the page it was.
    pub tab: TabId,
    pub nav: u64,
    /// Who asked, for each address: its site, and that it may not save files.
    pub urls: Vec<(String, String, bool)>,
    /// Those that were opened all the same, as the user has allowed.
    passed: Vec<String>,
}

#[derive(Debug, Default)]
pub struct Popups {
    blocked: Vec<Blocked>,
}

impl Popups {
    /// Notes one. Returns whether that is news.
    pub fn block(&mut self, (tab, nav): (TabId, u64), url: &str, by: String, no_downloads: bool) -> bool {
        // (A page may ask a thousand times; and an address may be a megabyte.)
        if url.len() > 8192 || oxide_core::is_internal_url(url) {
            return false;
        }
        self.blocked.retain(|b| b.tab != tab || b.nav == nav);
        let i = self.blocked.iter().position(|b| b.tab == tab).unwrap_or_else(|| {
            self.blocked.push(Blocked { tab, nav, urls: Vec::new(), passed: Vec::new() });
            self.blocked.len() - 1
        });
        let b = &mut self.blocked[i];
        if b.urls.len() + b.passed.len() >= MOST || b.urls.iter().map(|u| &u.0).chain(&b.passed).any(|u| u == url) {
            return false;
        }
        b.urls.push((url.into(), by, no_downloads));
        true
    }

    /// Lets the last one through.
    pub fn pass(&mut self, tab: TabId) -> Option<(String, String, bool)> {
        let b = self.blocked.iter_mut().find(|b| b.tab == tab)?;
        let last = b.urls.pop()?;
        b.passed.push(last.0.clone());
        Some(last)
    }

    /// Takes what was blocked for a tab's page.
    pub fn take(&mut self, tab: TabId) -> Option<Blocked> {
        let b = self.blocked.iter_mut().find(|b| b.tab == tab && !b.urls.is_empty())?;
        // (What it had stays counted: a page doesn't get to ask for it again.)
        b.passed.extend(b.urls.iter().map(|u| u.0.clone()));
        Some(Blocked { tab, nav: b.nav, urls: std::mem::take(&mut b.urls), passed: Vec::new() })
    }

    /// Forgets pages that are gone.
    pub fn retain(&mut self, there: impl Fn(TabId, u64) -> bool) {
        self.blocked.retain(|b| there(b.tab, b.nav));
    }

    pub fn of(&self, tab: TabId) -> Option<&Blocked> {
        self.blocked.iter().find(|b| b.tab == tab && !b.urls.is_empty())
    }
}

/// The bar over the page of the active tab.
pub fn draw(ui: &mut Ui, shell: &Shell, area: Rect, actions: &mut Vec<Action>) {
    let Some((tab, nav)) = shell.browser.active_tab().map(|t| (t.id, t.nav)) else { return };
    // (Not over the page that comes next.)
    let Some(b) = shell.popups.of(tab).filter(|b| b.nav == nav) else { return };
    let tk = ui.theme.tokens;
    let p = *ui.theme.p();
    let site = shell.site_of(tab);
    let what = match b.urls.as_slice() {
        [(url, ..)] => format!("Blocked a tab this page wanted to open: {}", oxide_core::host_of(url)),
        all => format!("Blocked {} tabs this page wanted to open", all.len()),
    };
    let (bh, pad) = (tk.space.s8.max(tk.type_.title.line_height + tk.space.s2), tk.space.s2);
    let (title, b_icon) = (tk.type_.title, tk.size.icon_button);
    let open_w = widgets::button_width(ui, "Open");
    let allow = site.as_ref().map(|s| format!("Always allow {s}"));
    let allow_w = allow.as_ref().map_or(0.0, |a| widgets::button_width(ui, a) + tk.space.s2);
    let icon_w = tk.icon.size + tk.space.s3 + tk.space.s2;
    let text_w = ui.measure(&title, &what).width;
    let fixed = pad + icon_w + tk.space.s4 + open_w + tk.space.s2 + b_icon + pad;
    // The long button goes on a second line where there is no room.
    let two = fixed + allow_w + text_w.min(200.0) > area.w - tk.space.s4;
    let w = (fixed + text_w + if two { 0.0 } else { allow_w }).min(area.w - tk.space.s4);
    let h = bh + 2.0 * pad + if two && allow.is_some() { bh + pad } else { 0.0 };
    let r = Rect::new((area.center().x - w * 0.5).round(), area.y + tk.space.s2, w, h);
    ui.quad(Quad::shadow(r.translate(0.0, 4.0), tk.radius.md, 16.0, p.shadow));
    ui.panel(r, p.bg_elevated, tk.radius.md, p.border_strong);
    ui.block(id("popups.bar"), r);
    let y = r.y + pad;
    let ir = Rect::new(r.x + pad + tk.space.s2, y, tk.icon.size, bh);
    ui.icon(Icon::Layers, ir, p.text_primary, tk.icon.rest_opacity, p.bg_elevated);
    let mut x = r.right() - pad - b_icon;
    let close = Rect::new(x, y + ((bh - b_icon) * 0.5).round(), b_icon, b_icon);
    if ui.icon_button(id("popups.close"), Icon::X, close, p.bg_elevated, true).clicked {
        actions.push(Action::Popups(PopupAction::Close(tab)));
    }
    x -= tk.space.s2 + open_w;
    if widgets::button(ui, id("popups.open"), Rect::new(x, y, open_w, bh), "Open", false, true) {
        actions.push(Action::Popups(PopupAction::Open(tab)));
    }
    if let Some(a) = &allow {
        let aw = allow_w - tk.space.s2;
        let ar = if two {
            Rect::new((r.right() - pad - aw).max(r.x + pad), y + bh + pad, aw.min(r.w - 2.0 * pad), bh)
        } else {
            x -= allow_w;
            Rect::new(x, y, aw, bh)
        };
        if widgets::button(ui, id("popups.allow"), ar, a, false, true) {
            actions.push(Action::Popups(PopupAction::Allow(tab)));
        }
    }
    let tr = Rect::new(ir.right() + tk.space.s3, y, x - ir.right() - tk.space.s3 - tk.space.s2, bh);
    ui.label(&title, &what, tr, p.text_primary, Align::Start, Some(p.bg_elevated));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_a_page_wanted_is_remembered_while_it_is_there() {
        let mut p = Popups::default();
        let (a, b) = (TabId(1), TabId(2));
        assert!(p.block((a, 1), "https://x.test/", "a.test".into(), false));
        assert!(!p.block((a, 1), "https://x.test/", "a.test".into(), false), "said once");
        assert!(!p.block((a, 1), "oxide://settings", "a.test".into(), false));
        for i in 0..100 {
            p.block((b, 5), &format!("https://x.test/{i}"), "b.test".into(), false);
        }
        assert_eq!(p.of(b).unwrap().urls.len(), MOST);
        p.block((a, 2), "https://y.test/", "a.test".into(), true);
        assert_eq!(p.of(a).unwrap().urls.len(), 1, "another page starts anew");
        p.retain(|t, nav| (t, nav) == (a, 2));
        assert!(p.of(b).is_none() && p.take(a).is_some() && p.take(a).is_none());
    }
}
