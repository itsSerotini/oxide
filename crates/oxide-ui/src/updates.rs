//! The bar at the window's foot that tells of a new version of Oxide, or answers the
//! user who asked for one.

use oxide_core::updates::{State, Updates};
use oxide_gfx::{Quad, Rect};

use crate::shell::{Action, Shell};
use crate::ui::{Align, Ui, id};
use crate::widgets;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpdateAction {
    /// Ends Oxide, installs the new version and opens it.
    Restart,
    Later,
}

#[derive(Default)]
pub struct UpdateBar {
    pub updates: Option<Updates>,
    /// The user asked for new versions, and hears how it goes.
    pub asked: bool,
    /// They don't want this version now.
    pub later: Option<State>,
    /// Why it couldn't be installed.
    pub problem: Option<String>,
}

impl std::fmt::Debug for UpdateBar {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UpdateBar").field("asked", &self.asked).finish_non_exhaustive()
    }
}

/// Title, more about it, and whether it can be installed. `None`: nothing to tell.
fn words(bar: &UpdateBar, state: &State) -> Option<(String, String, bool)> {
    if let Some(p) = &bar.problem {
        return Some(("Oxide couldn't be updated".into(), p.clone(), false));
    }
    if let State::Ready(v) = state {
        let wanted = bar.asked || bar.later.as_ref() != Some(state);
        return wanted.then(|| (format!("Oxide {v} is ready"), "Restart to use it. Your tabs come back.".into(), true));
    }
    if !bar.asked {
        return None;
    }
    let this = format!("You have version {}.", oxide_core::updates::VERSION);
    Some(match state {
        State::Off(why) => ("No automatic updates".into(), format!("{why} {this}"), false),
        State::Idle | State::Looking => ("Looking for a new version…".into(), this, false),
        State::Current => ("Oxide is up to date".into(), this, false),
        State::Getting(v) => (format!("Getting Oxide {v}…"), this, false),
        State::Failed(why) => ("Couldn't look for a new version".into(), why.clone(), false),
        State::Ready(_) => return None,
    })
}

pub fn draw(ui: &mut Ui, shell: &mut Shell, w: f32, h: f32, actions: &mut Vec<Action>) {
    let Some(state) = shell.update.updates.as_ref().map(Updates::state) else { return };
    let Some((head, more, ready)) = words(&shell.update, &state) else { return };
    let tk = ui.theme.tokens;
    let p = *ui.theme.p();
    let (title, meta) = (tk.type_.title, tk.type_.meta);
    let pad = tk.space.s4;
    let bw = (w - 2.0 * pad).min(520.0);
    let r = Rect::new((w - bw - pad).round(), (h - tk.space.s12 - pad).round(), bw, tk.space.s12);
    ui.quad(Quad::shadow(r.translate(0.0, 4.0), tk.radius.md, 16.0, p.shadow));
    ui.quad(Quad::rect(r, p.bg_elevated).radius(tk.radius.md).border(tk.size.hairline, p.border_strong));
    ui.block(id("update.block"), r);
    let mut right = r.right() - tk.space.s2;
    let mut button = |ui: &mut Ui, key: &str, label: &str, primary: bool| {
        let bw = widgets::button_width(ui, label);
        right -= bw;
        let clicked = widgets::button(ui, id(key), Rect::new(right, r.center().y - tk.space.s4, bw, tk.space.s8), label, primary, true);
        right -= tk.space.s2;
        clicked
    };
    if ready && button(ui, "update.restart", "Restart", true) {
        actions.push(Action::Update(UpdateAction::Restart));
    }
    if button(ui, "update.later", if ready { "Later" } else { "Close" }, false) {
        actions.push(Action::Update(UpdateAction::Later));
    }
    let (x, y) = (r.x + pad, r.y + tk.space.s1);
    let tw = (right - x).max(0.0);
    ui.label(&title, &head, Rect::new(x, y, tw, title.line_height), p.text_primary, Align::Start, Some(p.bg_elevated));
    let y = y + title.line_height + 2.0;
    ui.label(&meta, &more, Rect::new(x, y, tw, meta.line_height), p.text_secondary, Align::Start, Some(p.bg_elevated));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_speaks_when_there_is_something_or_when_asked() {
        let ready = State::Ready("9.0.0".parse().unwrap());
        let mut bar = UpdateBar::default();
        assert!(words(&bar, &State::Current).is_none() && words(&bar, &State::Failed("x".into())).is_none());
        assert!(words(&bar, &ready).unwrap().2);
        bar.later = Some(ready.clone());
        assert!(words(&bar, &ready).is_none());
        assert!(words(&bar, &State::Ready("9.0.1".parse().unwrap())).is_some());
        bar.asked = true;
        assert!(words(&bar, &ready).is_some());
        for s in [State::Off("x"), State::Idle, State::Looking, State::Current, State::Failed("x".into())] {
            assert!(!words(&bar, &s).unwrap().2);
        }
    }
}
