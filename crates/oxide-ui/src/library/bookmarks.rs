//! `oxide://bookmarks`: all bookmarks, in folders and in the order the user gives them.

use std::collections::BTreeSet;
use std::path::PathBuf;

use oxide_core::TabId;
use oxide_core::bookmarks::{BAR, Bookmarks, Edit, FIRST, Mark, OTHER};
use oxide_gfx::{Color, Point, Quad, Rect};

use super::{BEYOND, Column, draw_link, go, keep_in_view, opens, wants_menu};
use crate::icons::Icon;
use crate::shell::{Action, Shell};
use crate::text_field::{Options, text_field};
use crate::ui::{Align, CursorKind, Id, Response, Ui, id};
use crate::widgets;

/// What a search shows at most.
const MOST: usize = 500;
/// How far the pointer goes before a press is a drag.
const DRAG: f32 = 4.0;

/// What needs the window (`app.rs`). Without a path the user is asked for one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FileAction {
    Import(Option<PathBuf>),
    Export(Option<PathBuf>),
}

/// A bookmark being changed: its number, name and address as typed so far.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Editor {
    id: i64,
    title: String,
    url: String,
    /// The address can't be one.
    refused: bool,
    /// The name is to get the keyboard.
    start: bool,
}

#[derive(Debug, Clone, Copy)]
struct Drag {
    id: i64,
    from: Point,
    moving: bool,
}

/// Where a bookmark goes that is let go here.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Goal {
    Before(usize),
    Into(i64),
}

#[derive(Debug)]
pub struct BookmarksPage {
    folder: i64,
    query: String,
    /// What a search found, for as long as neither changes.
    found: Option<(String, Vec<i64>, usize)>,
    chosen: BTreeSet<i64>,
    sure: bool,
    /// They go where the user puts them next.
    moving: Vec<i64>,
    edit: Option<Editor>,
    /// A folder was just made: the first with this number or a later one gets a name.
    new_folder: Option<i64>,
    drag: Option<Drag>,
    /// What came of a file.
    pub note: Option<String>,
    /// Some may be gone.
    stale: bool,
    /// How many bookmarks those are that were chosen as it was counted.
    counted: Option<(BTreeSet<i64>, usize)>,
    focus: Option<Id>,
}

impl Default for BookmarksPage {
    fn default() -> Self {
        Self {
            folder: BAR,
            query: String::new(),
            found: None,
            chosen: BTreeSet::new(),
            sure: false,
            moving: Vec::new(),
            edit: None,
            new_folder: None,
            drag: None,
            note: None,
            stale: false,
            counted: None,
            focus: None,
        }
    }
}

impl BookmarksPage {
    /// The bookmarks aren't what they were.
    pub fn changed(&mut self) {
        (self.found, self.counted, self.stale) = (None, None, true);
    }

    /// What was being dragged stays where it was.
    pub fn let_go(&mut self) {
        self.drag = None;
    }

    fn show(&mut self, folder: i64) {
        *self = Self { folder, moving: std::mem::take(&mut self.moving), ..Self::default() };
    }

    /// Shows a bookmark, to be changed.
    pub fn edit(&mut self, b: &Bookmarks, id: i64) {
        let Some(m) = b.get(id) else { return };
        self.show(m.parent);
        self.begin(m);
    }

    fn begin(&mut self, m: &Mark) {
        let url = m.url.clone().unwrap_or_default();
        self.edit = Some(Editor { id: m.id, title: m.title.clone(), url, refused: false, start: true });
    }

    /// So many bookmarks of a file came in, and others didn't.
    pub fn imported(&mut self, came: usize, left_out: usize) {
        let of = |n: usize| if n == 1 { "1 bookmark".to_string() } else { format!("{n} bookmarks") };
        let left_out = match left_out {
            0 => String::new(),
            n => format!(" {} left out: no address of the web, or too much.", if n == 1 { "1 was".into() } else { format!("{n} were") }),
        };
        self.show(OTHER);
        self.note = Some(match came {
            0 => format!("No bookmark of this file came in.{left_out}"),
            n => format!("{} came in, in the folder “Imported”.{left_out}", of(n)),
        });
    }

    /// The numbers of what is to be seen, and how many more were found.
    fn rows(&mut self, b: &Bookmarks) -> (Vec<i64>, usize) {
        let words: Vec<String> = self.query.split_whitespace().map(str::to_lowercase).collect();
        if words.is_empty() {
            return (b.in_folder(self.folder).map(|m| m.id).collect(), 0);
        }
        if self.found.as_ref().is_none_or(|(q, ..)| *q != self.query) {
            let has = |m: &&Mark| {
                let text = format!("{}\n{}", m.title, m.url.as_deref().map(oxide_core::shown_url).unwrap_or_default()).to_lowercase();
                words.iter().all(|w| text.contains(w.as_str()))
            };
            let mut all: Vec<i64> = b.all().iter().filter(has).map(|m| m.id).collect();
            let more = all.len().saturating_sub(MOST);
            all.truncate(MOST);
            self.found = Some((self.query.clone(), all, more));
        }
        self.found.as_ref().map(|(_, ids, more)| (ids.clone(), *more)).unwrap_or_default()
    }
}

pub fn draw(ui: &mut Ui, shell: &mut Shell, tab: TabId, frame: Rect, scroll: f32, actions: &mut Vec<Action>) -> f32 {
    let tk = ui.theme.tokens;
    let p = *ui.theme.p();
    let start = shell.takes_search(tab);
    let mut st = std::mem::take(&mut shell.bookmarks_page);
    let marks = std::mem::take(&mut shell.browser.bookmarks);
    if !marks.is_folder(st.folder) {
        st.folder = BAR;
    }
    if let Some(from) = st.new_folder
        && let Some(m) = marks.in_folder(st.folder).find(|m| m.id >= from && m.url.is_none())
    {
        st.new_folder = None;
        st.begin(m);
    }
    if std::mem::take(&mut st.stale) && !(st.chosen.is_empty() && st.moving.is_empty()) {
        let there: std::collections::HashSet<i64> = marks.all().iter().map(|m| m.id).collect();
        st.chosen.retain(|id| there.contains(id));
        st.moving.retain(|id| there.contains(id));
    }
    let searching = !st.query.trim().is_empty();
    if let (Some(d), Some(at)) = (&mut st.drag, ui.input.mouse) {
        d.moving |= !searching && ((at.x - d.from.x).abs() > DRAG || (at.y - d.from.y).abs() > DRAG);
    }
    let before = (st.folder, st.query.clone());

    let mut col = Column::of(ui, frame, scroll);
    let top = col.y;
    let query = st.query.clone();
    col.head(ui, "Bookmarks", |ui, r| {
        let key = id("bookmarks.search");
        if start {
            (ui.state.focus, ui.state.focus_visible) = (Some(key), false);
        }
        let out = text_field(ui, key, r, &query, Options { hint: "Search bookmarks", ..Options::default() });
        if let Some(t) = out.changed {
            st.query = t;
        }
        if out.cancelled {
            st.query.clear();
        }
    });
    let searching = !st.query.trim().is_empty();

    // The two folders there always are, and what can be done.
    let way = marks.way_to(st.folder);
    let of = usize::from(way[0] == OTHER);
    let seg = Rect::new(col.x, col.y, col.w.min(320.0), tk.space.s8);
    if let Some(i) = widgets::segmented(ui, id("bookmarks.root"), seg, &[marks.name(BAR), marks.name(OTHER)], of) {
        st.show([BAR, OTHER][i]);
    }
    col.y += seg.h + tk.space.s3;
    let many = marks.in_folder(st.folder).nth(1).is_some();
    let all = [
        ("New folder", false, !searching),
        ("Sort by name", false, many && !searching),
        ("Import…", false, true),
        ("Export…", false, !marks.is_empty()),
    ];
    match col.buttons(ui, "bookmarks.do", &all) {
        Some(0) => {
            st.new_folder = Some(marks.next());
            actions.push(Action::Marks(Edit::AddFolder { parent: st.folder, at: None, title: String::new() }));
        }
        Some(1) => actions.push(Action::Marks(Edit::Sort(st.folder))),
        Some(2) => actions.push(Action::MarkFile(FileAction::Import(None))),
        Some(_) => actions.push(Action::MarkFile(FileAction::Export(None))),
        None => {}
    }
    if let Some(note) = st.note.clone() {
        col.y += tk.space.s3;
        col.text(ui, &tk.type_.body, &note, p.text_secondary);
    }

    // The folders around this one.
    let mut goal = None;
    let dragged = st.drag.filter(|d| d.moving).map(|d| d.id);
    if way.len() > 1 && !searching {
        col.y += tk.space.s4;
        let mut x = col.x;
        for (i, f) in way.iter().enumerate() {
            let name = marks.name(*f);
            let last = i + 1 == way.len();
            let w = (ui.measure(&tk.type_.title, name).width.ceil() + tk.space.s4).min(col.w * 0.5);
            if x + w > col.x + col.w && x > col.x {
                (x, col.y) = (col.x, col.y + tk.space.s8);
            }
            let r = Rect::new(x, col.y, w, tk.space.s8);
            let resp = ui.interact(id(("bookmarks.way", f)), r, true);
            let over = dragged.is_some() && !last && ui.input.mouse.is_some_and(|m| r.contains(m));
            if over {
                goal = Some(Goal::Into(*f));
            }
            ui.fill(r, if over { p.accent.fade(0.25) } else { p.bg_hover.fade(resp.hover_t) }, tk.radius.sm);
            let color = if last { p.text_primary } else { p.text_secondary };
            ui.label(&tk.type_.title, name, r.inset_xy(tk.space.s2, 0.0), color, Align::Start, Some(p.bg_canvas));
            if resp.focused {
                ui.focus_ring(r, tk.radius.sm);
            }
            if resp.clicked && !last {
                st.show(*f);
            }
            x += w;
            if !last {
                ui.icon(Icon::ChevronRight, Rect::new(x, r.y, tk.icon.size, r.h), p.text_tertiary, 1.0, p.bg_canvas);
                x += tk.icon.size;
            }
        }
        col.y += tk.space.s8;
    }

    chosen_bar(ui, &mut st, &marks, &mut col, searching, actions);

    col.y += tk.space.s4;
    ui.hairline_h(col.x, col.y, col.w, p.border);
    col.y += tk.space.s1;
    let (rows, more) = st.rows(&marks);
    if rows.is_empty() {
        col.y += tk.space.s6;
        let text = if searching { "Nothing found." } else { "Nothing is in this folder yet." };
        col.text(ui, &tk.type_.body, text, p.text_secondary);
    }
    let row_h = tk.size.palette_row;
    let seen = (frame.y - BEYOND, frame.bottom() + BEYOND);
    let mut line = None;
    for (i, &mark) in rows.iter().enumerate() {
        if st.edit.as_ref().is_some_and(|e| e.id == mark) {
            editor(ui, &mut st, &marks, &mut col, (i, rows.len()), searching, actions);
            continue;
        }
        let r = Rect::new(col.x, col.y, col.w, row_h);
        col.y += row_h;
        // (What is being dragged stays, or letting it go would do nothing.)
        if (r.bottom() < seen.0 || r.y > seen.1) && dragged != Some(mark) {
            continue;
        }
        let Some(m) = marks.get(mark) else { continue };
        if let (Some(d), Some(at)) = (dragged, ui.input.mouse)
            && (r.x..r.right()).contains(&at.x)
        {
            let part = (at.y - r.y) / r.h;
            if (0.0..1.0).contains(&part) {
                goal = match part {
                    0.25..0.75 if m.url.is_none() && m.id != d => Some(Goal::Into(m.id)),
                    ..0.5 => Some(Goal::Before(i)),
                    _ => Some(Goal::Before(i + 1)),
                };
            } else if i + 1 == rows.len() && part >= 1.0 && at.y < r.bottom() + 4.0 * r.h {
                goal = Some(Goal::Before(i + 1));
            }
        }
        match goal {
            Some(Goal::Before(n)) if n == i || n == i + 1 => line = Some(if n == i { r.y } else { r.bottom() }),
            _ => {}
        }
        row(ui, shell, &mut st, m, r, (goal == Some(Goal::Into(mark)), dragged == Some(mark)), actions);
    }
    if more > 0 {
        col.y += tk.space.s3;
        col.text(ui, &tk.type_.body, &format!("And {more} more: another word narrows it down."), p.text_secondary);
    }

    // Letting it go.
    if let Some(d) = &mut st.drag {
        let at = ui.input.mouse.unwrap_or(d.from);
        if d.moving {
            ui.cursor = CursorKind::Grabbing;
            if let (Some(y), Some(Goal::Before(_))) = (line, goal) {
                ui.fill(Rect::new(col.x, y - 1.0, col.w, 2.0), p.accent, 0.0);
            }
            // At the edges the page moves along.
            let edge = tk.space.s12;
            let by = if at.y < frame.y + edge {
                -10.0
            } else if at.y > frame.bottom() - edge {
                10.0
            } else {
                0.0
            };
            if by != 0.0 && ui.input.down {
                *shell.page_scroll.entry(tab).or_insert(0.0) += by;
                shell.scroll_jumps.insert(tab);
                ui.wants_redraw = true;
            }
        }
        if !ui.input.down {
            let ids = if st.chosen.contains(&d.id) { rows.iter().copied().filter(|r| st.chosen.contains(r)).collect() } else { vec![d.id] };
            // (If the button went up while the page was out of sight, it is over.)
            let goal = goal.filter(|_| d.moving && ui.input.released);
            if goal.is_some() {
                st.chosen.clear();
            }
            match goal {
                Some(Goal::Before(at)) => actions.push(Action::Marks(Edit::Move { ids, parent: st.folder, at: Some(at) })),
                Some(Goal::Into(parent)) => actions.push(Action::Marks(Edit::Move { ids, parent, at: None })),
                None => {}
            }
            st.drag = None;
            ui.wants_redraw = true;
        }
    }

    if before != (st.folder, st.query.clone()) {
        if before.1 != st.query {
            (st.edit, st.sure, st.drag) = (None, false, None);
            st.chosen.clear();
        }
        shell.page_scroll.insert(tab, 0.0);
        shell.scroll_jumps.insert(tab);
        ui.wants_redraw = true;
    } else if let Some(to) = keep_in_view(ui, &mut st.focus, frame, scroll) {
        shell.page_scroll.insert(tab, to);
        ui.wants_redraw = true;
    }
    shell.bookmarks_page = st;
    shell.browser.bookmarks = marks;
    col.y - top + 2.0 * tk.space.s8
}

/// What can be done with those that are chosen, or on their way to another folder.
fn chosen_bar(ui: &mut Ui, st: &mut BookmarksPage, marks: &Bookmarks, col: &mut Column, searching: bool, actions: &mut Vec<Action>) {
    let s = ui.theme.tokens.space;
    if !st.moving.is_empty() {
        col.y += s.s4;
        let put = format!("Put {} here", st.moving.len());
        match col.buttons(ui, "bookmarks.moving", &[(&put, true, !searching), ("Leave them where they are", false, true)]) {
            Some(0) => {
                let ids = std::mem::take(&mut st.moving);
                actions.push(Action::Marks(Edit::Move { ids, parent: st.folder, at: None }));
                st.chosen.clear();
            }
            Some(_) => st.moving.clear(),
            None => {}
        }
    } else if !st.chosen.is_empty() {
        col.y += s.s4;
        let ids: Vec<i64> = st.chosen.iter().copied().collect();
        if st.counted.as_ref().is_none_or(|c| c.0 != st.chosen) {
            st.counted = Some((st.chosen.clone(), marks.count_in(&ids)));
        }
        let n = st.counted.as_ref().map_or(0, |c| c.1);
        let delete = match (st.sure, n) {
            (true, _) => "Yes, delete them".to_string(),
            (_, 0 | 1) => "Delete".into(),
            _ => format!("Delete {n} bookmarks"),
        };
        match col.buttons(
            ui,
            "bookmarks.chosen",
            &[(&delete, true, true), ("Move to another folder…", false, true), ("Choose none", false, true)],
        ) {
            Some(0) if st.sure || n <= 1 => {
                actions.push(Action::Marks(Edit::Delete(ids)));
                (st.chosen, st.sure) = Default::default();
            }
            Some(0) => st.sure = true,
            Some(1) => {
                // (As they are in their folder.)
                st.moving = marks.all().iter().map(|m| m.id).filter(|id| st.chosen.contains(id)).collect();
                st.chosen.clear();
            }
            Some(_) => (st.chosen, st.sure) = Default::default(),
            None => {}
        }
    }
}

/// A bookmark or folder. `state`: something is about to be put into it; it is being moved.
fn row(ui: &mut Ui, shell: &mut Shell, st: &mut BookmarksPage, m: &Mark, r: Rect, state: (bool, bool), actions: &mut Vec<Action>) {
    let tk = ui.theme.tokens;
    let p = *ui.theme.p();
    let bg = p.bg_canvas;
    let resp: Response = ui.interact(id(("bookmarks.row", m.id)), r, true);
    let on = st.chosen.contains(&m.id) || st.moving.contains(&m.id);
    let fill = match state {
        (true, _) => bg.mix(p.accent, 0.3),
        _ if on => bg.mix(p.accent, 0.12),
        _ => bg.mix(p.bg_hover, if state.1 { 1.0 } else { resp.hover_t }),
    };
    ui.fill(r, fill, tk.radius.sm);
    if resp.press_started
        && let Some(from) = ui.input.mouse
    {
        st.drag = Some(Drag { id: m.id, from, moving: false });
    }
    if let Some(new) = opens(ui, &resp).filter(|_| !st.drag.is_some_and(|d| d.moving)) {
        match &m.url {
            Some(u) => actions.push(go(u, new)),
            None => st.show(m.id),
        }
    }
    let b = tk.space.s4;
    let tick = Rect::new(r.x + tk.space.s2, (r.center().y - b * 0.5).round(), b, b);
    if widgets::tick(ui, id(("bookmarks.tick", m.id)), tick, on) {
        if !st.chosen.remove(&m.id) {
            st.chosen.insert(m.id);
        }
        st.sure = false;
    }
    let ib = tk.size.icon_button;
    let mut x = r.right() - tk.space.s1;
    let mut button = |ui: &mut Ui, what: &str, icon, tip: &str| {
        x -= ib;
        let br = Rect::new(x, (r.center().y - ib * 0.5).round(), ib, ib);
        let resp = ui.icon_button(id(("bookmarks", what, m.id)), icon, br, fill, true);
        if resp.hovered || resp.focused {
            shell.tip = Some((tip.into(), None, br));
        }
        resp.clicked
    };
    if button(ui, "delete", Icon::X, if m.url.is_some() { "Delete" } else { "Delete the folder" }) {
        match m.url {
            Some(_) => actions.push(Action::Marks(Edit::Delete(vec![m.id]))),
            // (What is in it goes too: that is said first.)
            None => (st.chosen, st.sure) = (BTreeSet::from([m.id]), false),
        }
    }
    if button(ui, "edit", Icon::More, "Change the name, address or place") || wants_menu(ui, &resp) {
        st.begin(m);
    }
    let left = tick.right() + tk.space.s3;
    let room = Rect::new(left, r.y, (x - tk.space.s2 - left).max(0.0), r.h);
    match &m.url {
        Some(u) => draw_link(ui, room, u, &m.title, fill),
        None => {
            let pic = Rect::new(room.x, r.y, tk.icon.size, r.h);
            ui.icon(Icon::Folder, pic, p.text_secondary, 1.0, fill);
            let tx = pic.right() + tk.space.s3;
            let text = Rect::new(tx, r.y, (room.right() - tx).max(0.0), r.h);
            ui.label(&tk.type_.body, &m.title, text, p.text_primary, Align::Start, Some(fill));
        }
    }
    if resp.focused {
        ui.focus_ring(r, tk.radius.sm);
    }
}

/// The name and address of a bookmark, in place of its row. `at`: which it is, of how many.
fn editor(
    ui: &mut Ui,
    st: &mut BookmarksPage,
    marks: &Bookmarks,
    col: &mut Column,
    at: (usize, usize),
    searching: bool,
    actions: &mut Vec<Action>,
) {
    let tk = ui.theme.tokens;
    let p = *ui.theme.p();
    let Some(mut e) = st.edit.take() else { return };
    let Some(m) = marks.get(e.id) else { return };
    let link = m.url.is_some();
    let pad = tk.space.s4;
    let fields = if link { 2.0 } else { 1.0 };
    let note = if e.refused { tk.type_.meta.line_height + tk.space.s2 } else { 0.0 };
    // (The buttons may need two rows.)
    let two = col.w < 460.0;
    let buttons = if two { 2.0 * tk.space.s8 + tk.space.s2 } else { tk.space.s8 };
    let h = 2.0 * pad + fields * (tk.size.omnibox + tk.space.s2) + note + tk.space.s2 + buttons;
    let r = Rect::new(col.x, col.y + tk.space.s2, col.w, h);
    ui.quad(Quad::rect(r, p.bg_surface).radius(tk.radius.md).border(tk.size.hairline, p.border));
    let mut inner = Column { x: r.x + pad, y: r.y + pad, w: r.w - 2.0 * pad };
    let (mut save, mut done) = (false, false);
    let mut field = |ui: &mut Ui, inner: &mut Column, what: &str, text: &mut String, hint: &str, mono: bool, start: bool| {
        let key = id(("bookmarks.field", what, e.id));
        if start {
            // As if by the keyboard: what is typed takes the old name's place.
            (ui.state.focus, ui.state.focus_visible) = (Some(key), true);
        }
        let fr = Rect::new(inner.x, inner.y, inner.w, tk.size.omnibox);
        let out = text_field(ui, key, fr, text, Options { hint, mono, ..Options::default() });
        if let Some(t) = out.changed.or(out.left) {
            *text = t;
        }
        save |= out.entered;
        done |= out.cancelled;
        inner.y += tk.size.omnibox + tk.space.s2;
    };
    let start = std::mem::take(&mut e.start);
    field(ui, &mut inner, "title", &mut e.title, "Name", false, start);
    if link {
        let old = e.url.clone();
        field(ui, &mut inner, "url", &mut e.url, "Address", true, false);
        e.refused &= old == e.url;
    }
    if e.refused {
        let color: Color = p.danger;
        inner.text(ui, &tk.type_.meta, "This can't be the address of a bookmark.", color);
        inner.y += tk.space.s2;
    }
    inner.y += tk.space.s2;
    let (first, last) = (at.0 == 0 || searching, at.0 + 1 == at.1 || searching);
    match inner.buttons(
        ui,
        "bookmarks.edit",
        &[("Save", true, true), ("Cancel", false, true), ("Up", false, !first), ("Down", false, !last), ("Delete", false, true)],
    ) {
        Some(0) => save = true,
        Some(1) => done = true,
        Some(2) => actions.push(Action::Marks(Edit::Move { ids: vec![e.id], parent: m.parent, at: Some(at.0 - 1) })),
        Some(3) => actions.push(Action::Marks(Edit::Move { ids: vec![e.id], parent: m.parent, at: Some(at.0 + 2) })),
        Some(_) if link => {
            actions.push(Action::Marks(Edit::Delete(vec![e.id])));
            done = true;
        }
        Some(_) => {
            (st.chosen, st.sure) = (BTreeSet::from([e.id]), false);
            done = true;
        }
        None => {}
    }
    if save {
        let url = m.url.as_ref().filter(|old| **old != e.url);
        let url = url.map(|_| oxide_core::as_address(e.url.trim()).filter(|u| oxide_core::bookmarks::may_keep(u)));
        match url {
            Some(None) => e.refused = true,
            url => {
                actions.push(Action::Marks(Edit::Change { id: e.id, title: Some(e.title.clone()), url: url.flatten() }));
                done = true;
            }
        }
    }
    col.y = r.bottom() + tk.space.s2;
    if done {
        ui.wants_redraw = true;
    } else {
        st.edit = Some(e);
    }
    debug_assert!(m.id >= FIRST);
}
