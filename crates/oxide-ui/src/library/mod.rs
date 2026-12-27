//! What the window keeps for the user, and shows on pages of its own: `oxide://history`,
//! `oxide://bookmarks` and `oxide://passwords`, and the bar with bookmarks over the page.
//!
//! The window draws them itself, like the settings: no web page can open them, frame them or
//! ask for any part of them. Titles and addresses come from sites, and are only ever drawn as
//! text.

pub mod bar;
pub mod bookmarks;
pub mod history;
pub mod passwords;

use oxide_gfx::{Color, Rect, TextStyle};

use crate::chrome::favicon;
use crate::shell::Action;
use crate::ui::{Align, Id, Response, Ui, id};
use crate::widgets;

/// Rows beyond the edges of the window that the keyboard can still go to.
const BEYOND: f32 = 200.0;

/// Whether a row or button that leads somewhere was used, and if so whether for a new tab.
fn opens(ui: &Ui, resp: &Response) -> Option<bool> {
    let middle = resp.hovered && ui.input.other_buttons.contains(&(1, false));
    (resp.clicked || middle).then_some(middle || ui.input.modifier_new_tab)
}

/// Whether its menu is asked for: with the other button, or the keyboard's key for it.
fn wants_menu(ui: &Ui, resp: &Response) -> bool {
    resp.hovered && ui.input.other_buttons.contains(&(2, true)) || resp.focused && ui.input.menu
}

/// A column on a page that grows downwards.
struct Column {
    x: f32,
    y: f32,
    w: f32,
}

impl Column {
    /// The middle of a page, `scroll` far down.
    fn of(ui: &Ui, frame: Rect, scroll: f32) -> Self {
        let s = ui.theme.tokens.space;
        let margin = if frame.w >= 600.0 { s.s6 } else { s.s3 };
        let w = (frame.w - 2.0 * margin).clamp(200.0, 880.0).floor();
        Column { x: (frame.x + ((frame.w - w) * 0.5).max(margin)).round(), y: frame.y + s.s8 - scroll, w }
    }

    /// The title of the page, with the field to search beside it.
    fn head(&mut self, ui: &mut Ui, title: &str, field: impl FnOnce(&mut Ui, Rect)) {
        let tk = ui.theme.tokens;
        let style = tk.type_.display;
        let tw = ui.measure(&style, title).width.ceil();
        let h = tk.size.omnibox;
        ui.label(&style, title, Rect::new(self.x, self.y, tw, h.max(style.line_height)), ui.theme.p().text_primary, Align::Start, None);
        let fw = (self.w - tw - tk.space.s6).min(360.0);
        if fw >= 180.0 {
            field(ui, Rect::new(self.x + self.w - fw, self.y, fw, h));
            self.y += h.max(style.line_height);
        } else {
            self.y += style.line_height + tk.space.s3;
            field(ui, Rect::new(self.x, self.y, self.w, h));
            self.y += h;
        }
        self.y += tk.space.s4;
    }

    /// Buttons, in as many rows as they need. Returns which was clicked. (Its label, whether
    /// it is the main one, and whether it can be used.)
    fn buttons(&mut self, ui: &mut Ui, key: &str, all: &[(&str, bool, bool)]) -> Option<usize> {
        let s = ui.theme.tokens.space;
        let (mut x, h) = (self.x, s.s8);
        let mut hit = None;
        for (i, (label, primary, enabled)) in all.iter().enumerate() {
            let w = widgets::button_width(ui, label).min(self.w);
            if x > self.x && x + w > self.x + self.w {
                (x, self.y) = (self.x, self.y + h + s.s2);
            }
            if widgets::button(ui, id((key, i)), Rect::new(x, self.y, w, h), label, *primary, *enabled) {
                hit = Some(i);
            }
            x += w + s.s2;
        }
        self.y += h;
        hit
    }

    fn text(&mut self, ui: &mut Ui, style: &TextStyle, text: &str, color: Color) {
        let m = ui.text_at(&style.wrapped(self.w), text, self.x, self.y, color);
        self.y += m.height.max(style.line_height);
    }
}

/// Scrolls so that what the keyboard is at is in view. `was`: what it was at.
fn keep_in_view(ui: &mut Ui, was: &mut Option<Id>, frame: Rect, scroll: f32) -> Option<f32> {
    let focus = ui.state.focus.filter(|_| ui.state.focus_visible);
    if focus == *was {
        return None;
    }
    *was = focus;
    let r = ui.state.focus_rect.filter(|_| focus.is_some())?;
    let edge = ui.theme.tokens.space.s12;
    let (over, under) = (frame.y + edge - r.y, r.bottom() + edge - frame.bottom());
    let by = if over > 0.0 { -over } else { under.max(0.0) };
    (by != 0.0).then(|| (scroll + by).max(0.0))
}

/// The picture and the text of a row: what it is called, and its address after that.
fn draw_link(ui: &mut Ui, r: Rect, url: &str, title: &str, bg: Color) {
    let tk = ui.theme.tokens;
    let p = *ui.theme.p();
    let pic = Rect::new(r.x, (r.center().y - tk.icon.size * 0.5).round(), tk.icon.size, tk.icon.size);
    favicon(ui, url, pic, bg, 1.0);
    let x = pic.right() + tk.space.s3;
    let room = (r.right() - x).max(0.0);
    let shown = oxide_core::shown_url(url);
    let title = if title.is_empty() { &shown } else { title };
    let tw = ui.measure(&tk.type_.body, title).width.ceil().min(room * 0.62);
    ui.label(&tk.type_.body, title, Rect::new(x, r.y, tw, r.h), p.text_primary, Align::Start, Some(bg));
    let ux = x + tw + tk.space.s3;
    ui.label(&tk.type_.url, &shown, Rect::new(ux, r.y, (r.right() - ux).max(0.0), r.h), p.text_tertiary, Align::Start, Some(bg));
}

/// Goes to an address as if the user had typed it.
fn go(url: &str, new_tab: bool) -> Action {
    Action::Go { url: url.into(), new_tab }
}
