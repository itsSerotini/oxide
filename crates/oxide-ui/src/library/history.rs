//! `oxide://history`: where the user was, by day.

use std::collections::BTreeSet;

use oxide_core::past::{self, Finder, Found, Wanted};
use oxide_core::{Browser, TabId};
use oxide_gfx::Rect;

use super::{BEYOND, Column, draw_link, go, keep_in_view, opens};
use crate::commands::Command;
use crate::icons::Icon;
use crate::shell::{Action, Shell};
use crate::text_field::{Options, text_field};
use crate::ui::{Align, Id, Ui, id};
use crate::widgets;

/// How many visits it asks for at first. More come as the user goes on down.
const AT_FIRST: usize = 200;

/// What the user was asked about, before it is deleted.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Sure {
    Day(String),
    Chosen,
}

#[derive(Debug, Default)]
pub struct HistoryPage {
    query: String,
    found: Found,
    asked: Wanted,
    /// What the history was as that was asked: how many are in memory, and the newest.
    of: (usize, i64),
    /// Looks in the profile, if there is one.
    pub finder: Option<Finder>,
    chosen: BTreeSet<String>,
    sure: Option<Sure>,
    focus: Option<Id>,
}

impl HistoryPage {
    /// The history isn't what it was.
    pub fn changed(&mut self) {
        self.of = (usize::MAX, 0);
    }

    /// Takes what was found. True if there was anything.
    pub fn hear(&mut self) -> bool {
        let Some(found) = self.finder.as_ref().and_then(Finder::answer) else { return false };
        self.take(found);
        true
    }

    fn take(&mut self, found: Found) {
        self.found = found;
        self.chosen.retain(|u| self.found.visits.iter().any(|v| v.url == *u));
    }

    /// Looks again if that could find something else than what is there.
    fn look(&mut self, browser: &Browser) {
        let of = (browser.history.len(), browser.history.first().map_or(0, |h| h.last));
        let most = self.asked.most.max(AT_FIRST);
        if of == self.of && self.asked.words == self.query && self.asked.most == most {
            return;
        }
        self.of = of;
        self.asked = Wanted { words: self.query.clone(), most, no: self.asked.no + 1 };
        match &self.finder {
            Some(f) => f.ask(self.asked.clone()),
            None => self.take(past::in_memory(&browser.history, &self.asked)),
        }
    }
}

pub fn draw(ui: &mut Ui, shell: &mut Shell, tab: TabId, frame: Rect, scroll: f32, actions: &mut Vec<Action>) -> f32 {
    let tk = ui.theme.tokens;
    let p = *ui.theme.p();
    let bg = p.bg_canvas;
    let start = shell.takes_search(tab);
    let mut st = std::mem::take(&mut shell.history_page);
    let mut col = Column::of(ui, frame, scroll);
    let top = col.y;

    let query = st.query.clone();
    col.head(ui, "History", |ui, r| {
        let key = id("history.search");
        if start {
            (ui.state.focus, ui.state.focus_visible) = (Some(key), false);
        }
        let out = text_field(ui, key, r, &query, Options { hint: "Search history", ..Options::default() });
        if let Some(t) = out.changed {
            st.query = t;
        }
        if out.cancelled {
            st.query.clear();
        }
    });
    if st.query != query {
        (st.asked.most, st.sure) = (0, None);
        st.chosen.clear();
        shell.page_scroll.insert(tab, 0.0);
        ui.wants_redraw = true;
    }
    st.look(&shell.browser);

    // What can be done with all of it, or with those that are chosen.
    if st.chosen.is_empty() {
        let all = !st.query.trim().is_empty() && !st.found.visits.is_empty();
        let mut row = vec![("Clear browsing data…", false, true)];
        if all {
            row.push(("Choose all of these", false, true));
        }
        match col.buttons(ui, "history.do", &row) {
            Some(0) => actions.push(Action::Run(Command::ClearBrowsingData)),
            Some(_) => st.chosen = st.found.visits.iter().map(|v| v.url.clone()).collect(),
            None => {}
        }
    } else {
        let n = st.chosen.len();
        let sure = st.sure == Some(Sure::Chosen);
        let delete = match (sure, n) {
            (true, _) => "Yes, delete them".to_string(),
            (false, 1) => "Delete 1 page".into(),
            (false, n) => format!("Delete {n} pages"),
        };
        match col.buttons(ui, "history.chosen", &[(&delete, true, true), ("Choose none", false, true)]) {
            Some(0) if sure || n == 1 => {
                actions.push(Action::ForgetVisits(std::mem::take(&mut st.chosen).into_iter().collect()));
                st.sure = None;
            }
            Some(0) => st.sure = Some(Sure::Chosen),
            Some(_) => (st.chosen, st.sure) = Default::default(),
            None => {}
        }
    }

    if st.found.visits.is_empty() && st.found.no == st.asked.no {
        col.y += tk.space.s6;
        let text = if st.query.trim().is_empty() { "Pages you visit are listed here." } else { "Nothing found." };
        col.text(ui, &tk.type_.body, text, p.text_secondary);
    }

    let seen = (frame.y - BEYOND, frame.bottom() + BEYOND);
    let row_h = tk.size.palette_row;
    let mut day = "";
    let mut forget = None;
    for v in &st.found.visits {
        if v.day != day {
            day = &v.day;
            col.y += tk.space.s6;
            let r = Rect::new(col.x, col.y, col.w, tk.space.s8);
            if r.bottom() > seen.0 && r.y < seen.1 {
                ui.label(&tk.type_.title, &past::day_name(day, &st.found), r, p.text_primary, Align::Start, None);
                let sure = st.sure == Some(Sure::Day(v.day.clone()));
                let label = if sure { "Yes, delete the day" } else { "Delete this day" };
                let w = widgets::button_width(ui, label);
                if widgets::button(ui, id(("history.day", day)), Rect::new(r.right() - w, r.y, w, r.h), label, sure, true) {
                    st.sure = (!sure).then(|| Sure::Day(v.day.clone()));
                    if sure {
                        actions.push(Action::ForgetDay(v.day.clone()));
                    }
                }
            }
            col.y += r.h + tk.space.s2;
            ui.hairline_h(col.x, col.y, col.w, p.border);
            // (Rows have a colour, which would cover it.)
            col.y += tk.space.s1;
        }
        let r = Rect::new(col.x, col.y, col.w, row_h);
        col.y += row_h;
        if r.bottom() < seen.0 || r.y > seen.1 {
            continue;
        }
        let key = (&v.day, &v.url);
        let resp = ui.interact(id(("history.row", key)), r, true);
        let on = st.chosen.contains(&v.url);
        let fill = if on { bg.mix(p.accent, 0.12) } else { bg.mix(p.bg_hover, resp.hover_t) };
        ui.fill(r, fill, tk.radius.sm);
        if let Some(new) = opens(ui, &resp) {
            actions.push(go(&v.url, new));
        }
        let b = tk.space.s4;
        let box_ = Rect::new(r.x + tk.space.s2, (r.center().y - b * 0.5).round(), b, b);
        if widgets::tick(ui, id(("history.tick", key)), box_, on) {
            if !st.chosen.remove(&v.url) {
                st.chosen.insert(v.url.clone());
            }
            st.sure = None;
        }
        let time = Rect::new(box_.right() + tk.space.s3, r.y, tk.space.s12, r.h);
        ui.label(&tk.type_.meta, &v.time, time, p.text_tertiary, Align::Start, None);
        let bin = tk.size.icon_button;
        let bin = Rect::new(r.right() - bin - tk.space.s1, (r.center().y - bin * 0.5).round(), bin, bin);
        let x = time.right() + tk.space.s1;
        draw_link(ui, Rect::new(x, r.y, bin.x - x - tk.space.s2, r.h), &v.url, &v.title, fill);
        let del = ui.icon_button(id(("history.delete", key)), Icon::X, bin, fill, true);
        if del.clicked {
            forget = Some(v.url.clone());
        }
        if del.hovered || del.focused {
            shell.tip = Some(("Delete this page from the history".into(), None, bin));
        }
        if resp.focused {
            ui.focus_ring(r, tk.radius.sm);
        }
    }
    actions.extend(forget.map(|u| Action::ForgetVisits(vec![u])));

    // More, before the user is at the end of what is there.
    if st.found.more && st.found.no == st.asked.no && col.y < frame.bottom() + frame.h {
        st.asked.most *= 2;
        st.changed();
        ui.wants_redraw = true;
    }
    if let Some(to) = keep_in_view(ui, &mut st.focus, frame, scroll) {
        shell.page_scroll.insert(tab, to);
        ui.wants_redraw = true;
    }
    shell.history_page = st;
    col.y - top + 2.0 * tk.space.s8
}
