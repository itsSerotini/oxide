//! The bar at the window's foot that tells of a new version of Oxide, or answers the
//! user who asked for one.

use oxide_core::updates::{How, State, Updates};
use oxide_gfx::{Quad, Rect};
use oxide_setup::release::Version;

use crate::shell::{Action, Shell};
use crate::ui::{Align, Ui, id};
use crate::widgets;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpdateAction {
    /// Ends Oxide, puts the new version in place and opens it.
    Restart,
    /// Gets the version that was found.
    Get,
    /// Shows what is new in it.
    News(Version),
    /// Not another word after an update.
    Silent,
    Later,
}

/// Something that has just happened.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Note {
    /// This is a new version, and it works.
    Updated(Version),
    /// It didn't, and this is the one before.
    TakenBack(Version),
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
    pub note: Option<Note>,
    /// The settings page was saying it in the frame before.
    on_page: bool,
}

impl std::fmt::Debug for UpdateBar {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UpdateBar").field("asked", &self.asked).finish_non_exhaustive()
    }
}

/// What the bar says, and its buttons, the main one first.
type Words = (String, String, Vec<(&'static str, UpdateAction)>);

/// What the settings page says of new versions (`oxide://settings/info`), and what can be done
/// about it there besides looking again. `None`: this window doesn't look (a private one).
pub(crate) fn report(state: Option<&(State, How)>, asked: bool) -> Words {
    let this = format!("You have version {}.", oxide_core::updates::VERSION);
    let nothing = |head: &str, more: &str| (head.to_string(), more.to_string(), Vec::new());
    match state {
        None => nothing("No new versions here", "A private window doesn't look for them. Open this page in a normal window."),
        Some((State::Idle, _)) if !asked => nothing("Not checked yet", &this),
        Some((state, how)) => {
            let bar = UpdateBar { asked: true, ..UpdateBar::default() };
            let (head, more, mut buttons) = words(&bar, state, *how).unwrap_or_else(|| nothing("Not checked yet", &this));
            // (There is nothing to close on a page.)
            buttons.retain(|b| b.1 != UpdateAction::Later);
            (head, more, buttons)
        }
    }
}

/// `None`: nothing to tell.
fn words(bar: &UpdateBar, state: &State, how: How) -> Option<Words> {
    use UpdateAction as A;
    let close = ("Close", A::Later);
    if let Some(p) = &bar.problem {
        return Some(("Oxide couldn't be updated".into(), p.clone(), vec![close]));
    }
    match bar.note {
        Some(Note::Updated(v)) => {
            let more = "Your tabs, passwords and settings are as they were.".into();
            return Some((format!("This is Oxide {v}"), more, vec![("What's new", A::News(v)), close, ("Don't show again", A::Silent)]));
        }
        Some(Note::TakenBack(v)) => {
            let more = "So you have the version before again, and it isn't taken another time by itself.".into();
            return Some((format!("Oxide {v} didn't work here"), more, vec![close]));
        }
        None => {}
    }
    let this = format!("You have version {}.", oxide_core::updates::VERSION);
    let wanted = bar.asked || bar.later.as_ref() != Some(state);
    // What the user hears without having asked.
    match *state {
        // (In a browser that is never closed, a new version would never be used.)
        State::Ready(v, late) if wanted && (bar.asked || late || how != How::Auto) => {
            let more = "It is used once Oxide was closed, or now: your tabs come back, but not what you typed into pages.";
            return Some((format!("Oxide {v} is ready"), more.into(), vec![("Restart", A::Restart), ("Later", A::Later)]));
        }
        State::Found(v) if wanted && (bar.asked || matches!(how, How::Ask | How::Tell)) => {
            let main = if how == How::Tell && !bar.asked { ("What's new", A::News(v)) } else { ("Get it", A::Get) };
            return Some((format!("There is Oxide {v}"), this, vec![main, ("Later", A::Later)]));
        }
        _ => {}
    }
    if !bar.asked {
        return None;
    }
    Some(match state {
        State::Off(why) => ("No automatic updates".into(), format!("{why} {this}"), vec![close]),
        State::Idle | State::Looking => ("Looking for a new version…".into(), this, vec![close]),
        State::Current => ("Oxide is up to date".into(), this, vec![close]),
        State::Getting(v, 100) => (format!("Making Oxide {v} ready…"), this, vec![close]),
        State::Getting(v, percent) => (format!("Getting Oxide {v}: {percent}%"), this, vec![close]),
        State::Elsewhere => ("Another window is getting the new version".into(), this, vec![close]),
        State::Refused(v) => {
            (format!("There is Oxide {v}"), "It was here before, and didn't work.".into(), vec![("Try again", A::Get), close])
        }
        State::Costly(v) => (
            format!("There is Oxide {v}"),
            "It waits for a connection that doesn't cost by use.".into(),
            vec![("Get it now", A::Get), close],
        ),
        State::Failed(why) => ("Couldn't get a new version".into(), why.clone(), vec![close]),
        State::Ready(..) | State::Found(_) => return None,
    })
}

pub fn draw(ui: &mut Ui, shell: &mut Shell, w: f32, h: f32, actions: &mut Vec<Action>) {
    // Where the settings page says it all, only what it doesn't say is told here.
    if shell.settings_page.says_versions() && shell.update.problem.is_none() && shell.update.note.is_none() {
        shell.update.on_page = true;
        return;
    }
    // An answer that was read there isn't told once more. (Looked at only now: a look that was
    // just asked for has not begun yet, and the answer before it is still there.)
    let read = std::mem::take(&mut shell.update.on_page);
    let state = shell.update.updates.as_ref().map(Updates::state);
    if read && matches!(state, Some(State::Current | State::Off(_) | State::Failed(_))) {
        shell.update.asked = false;
    }
    let Some((state, how)) = shell.update.updates.as_ref().map(|u| (u.state(), u.wishes().how)) else { return };
    let Some((head, more, buttons)) = words(&shell.update, &state, how) else { return };
    let tk = ui.theme.tokens;
    let p = *ui.theme.p();
    let (title, meta) = (tk.type_.title, tk.type_.meta);
    let pad = tk.space.s4;
    let bw = (w - 2.0 * pad).min(520.0);
    let widths: Vec<f32> = buttons.iter().map(|b| widgets::button_width(ui, b.0) + tk.space.s2).collect();
    let tw = (bw - pad - 2.0 * tk.space.s2 - widths.iter().sum::<f32>()).max(0.0);
    let lines = widgets::wrap(ui, &meta, &more, tw);
    let tall = title.line_height + 2.0 + lines.len() as f32 * meta.line_height + 2.0 * tk.space.s2;
    let bh = tall.max(tk.space.s12).round();
    let r = Rect::new((w - bw - pad).round(), (h - bh - pad).round(), bw, bh);
    ui.quad(Quad::shadow(r.translate(0.0, 4.0), tk.radius.md, 16.0, p.shadow));
    ui.quad(Quad::rect(r, p.bg_elevated).radius(tk.radius.md).border(tk.size.hairline, p.border_strong));
    ui.block(id("update.block"), r);
    let mut right = r.right() - tk.space.s2;
    for (i, ((label, action), wide)) in buttons.into_iter().zip(widths).enumerate() {
        let bw = wide - tk.space.s2;
        let at = Rect::new(right - bw, r.center().y - tk.space.s4, bw, tk.space.s8);
        if widgets::button(ui, id(("update", i)), at, label, i == 0 && action != UpdateAction::Later, true) {
            actions.push(Action::Update(action));
        }
        right -= wide;
    }
    let (x, mut y) = (r.x + pad, r.y + ((bh - tall) * 0.5).max(0.0).round() + tk.space.s2);
    ui.label(&title, &head, Rect::new(x, y, tw, title.line_height), p.text_primary, Align::Start, Some(p.bg_elevated));
    y += title.line_height + 2.0;
    for l in lines {
        ui.label(&meta, &l, Rect::new(x, y, tw, meta.line_height), p.text_secondary, Align::Start, Some(p.bg_elevated));
        y += meta.line_height;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const V: Version = Version(9, 0, 0);

    fn main(bar: &UpdateBar, state: &State, how: How) -> Option<UpdateAction> {
        words(bar, state, how).map(|w| w.2[0].1)
    }

    #[test]
    fn it_speaks_when_there_is_something_or_when_asked() {
        use UpdateAction as A;
        let mut bar = UpdateBar::default();
        let quiet = [State::Off("x"), State::Idle, State::Looking, State::Current, State::Failed("x".into()), State::Costly(V)];
        let quiet = [&quiet[..], &[State::Getting(V, 5), State::Elsewhere, State::Refused(V)]].concat();
        for how in [How::Auto, How::Ask, How::Tell, How::Never] {
            assert!(quiet.iter().all(|s| words(&bar, s, how).is_none()));
        }
        // By itself, it isn't worth a word: until it has waited for days.
        let (ready, late, found) = (State::Ready(V, false), State::Ready(V, true), State::Found(V));
        assert_eq!((main(&bar, &ready, How::Auto), main(&bar, &late, How::Auto)), (None, Some(A::Restart)));
        assert_eq!((main(&bar, &ready, How::Ask), main(&bar, &found, How::Ask)), (Some(A::Restart), Some(A::Get)));
        assert_eq!((main(&bar, &found, How::Tell), main(&bar, &found, How::Never)), (Some(A::News(V)), None));
        // Later is later, for this one.
        bar.later = Some(found.clone());
        assert_eq!(main(&bar, &found, How::Ask), None);
        assert!(main(&bar, &State::Found(Version(9, 0, 1)), How::Ask).is_some());
        bar.asked = true;
        for how in [How::Auto, How::Ask, How::Tell, How::Never] {
            assert_eq!((main(&bar, &found, how), main(&bar, &ready, how)), (Some(A::Get), Some(A::Restart)));
            assert!(quiet.iter().all(|s| words(&bar, s, how).is_some()));
        }
        assert_eq!(main(&bar, &State::Refused(V), How::Auto), Some(A::Get));
        // What has just happened comes first.
        bar.note = Some(Note::Updated(V));
        assert_eq!(main(&bar, &ready, How::Auto), Some(A::News(V)));
        bar.note = Some(Note::TakenBack(V));
        assert_eq!(main(&bar, &ready, How::Auto), Some(A::Later));
    }

    #[test]
    fn the_settings_page_has_an_answer_for_every_state() {
        use UpdateAction as A;
        let say = |s: State, asked: bool| report(Some(&(s, How::Auto)), asked);
        assert_eq!(report(None, true).0, "No new versions here");
        assert_eq!(say(State::Idle, false).0, "Not checked yet");
        assert_eq!(say(State::Idle, true).0, "Looking for a new version…");
        assert_eq!(say(State::Looking, false).0, "Looking for a new version…");
        assert_eq!(say(State::Current, false).0, "Oxide is up to date");
        assert!(say(State::Off("why."), false).1.starts_with("why."));
        assert_eq!(say(State::Failed("no network".into()), false).1, "no network");
        assert!(say(State::Getting(V, 5), false).0.ends_with("5%"));
        assert!(!say(State::Elsewhere, false).0.is_empty());
        let can = |s: State| say(s, false).2.iter().map(|b| b.1).collect::<Vec<_>>();
        assert_eq!(can(State::Found(V)), [A::Get]);
        assert_eq!(can(State::Refused(V)), [A::Get]);
        assert_eq!(can(State::Costly(V)), [A::Get]);
        assert_eq!(can(State::Ready(V, false)), [A::Restart]);
        assert_eq!(can(State::Current), []);
    }

    /// The setup program has colours and choices of its own, which are to be the same.
    #[cfg(windows)]
    #[test]
    fn the_setup_program_is_like_the_browser() {
        use crate::tokens::{Theme, ThemeMode};
        use oxide_setup::window::{flow, look};
        let rgb = |c: oxide_gfx::Color| u32::from_str_radix(&crate::settings::look::color_text(c)[1..7], 16).unwrap();
        for (mode, l) in [(ThemeMode::Dark, look::DARK), (ThemeMode::Light, look::LIGHT)] {
            let t = Theme::new(mode);
            let p = t.p();
            for (name, a, b) in [
                ("canvas", rgb(p.bg_canvas), l.canvas),
                ("text", rgb(p.text_primary), l.text),
                ("text_2", rgb(p.text_secondary), l.text_2),
                ("accent", rgb(p.accent), l.accent),
                ("on_accent", rgb(p.on_accent), l.on_accent),
            ] {
                assert_eq!(format!("{a:06X}"), format!("{b:06X}"), "{name} {mode:?}");
            }
        }
        let Some(crate::settings::Kind::Choice(ours)) = crate::settings::find("updates.how").map(|d| d.kind) else { panic!() };
        assert_eq!(ours, flow::UPDATES);
        assert_eq!((crate::settings::find("updates.how").unwrap().warn)("never"), Some(flow::UPDATES_WARNING));
    }
}
