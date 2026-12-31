//! What the user does with tabs, groups and workspaces: their menus, the small panel that
//! names and colours them, the question before a workspace goes, and dragging. All of it is
//! drawn by the browser over the pages, which can neither see nor press any of it.

use oxide_core::{GroupColor, GroupId, Spot, TabId, Workspace};
use oxide_gfx::{Color, Point, Quad, Rect};

use crate::icons::Icon;
use crate::shell::{Action, Shell};
use crate::text_field::{self, text_field};
use crate::tokens::Palette;
use crate::ui::{Align, CursorKind, Response, Ui, id};
use crate::widgets;

/// How far the pointer goes with a tab before it is dragged, and not just chosen.
const SLACK: f32 = 6.0;

/// What a menu is of.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Of {
    Tab(TabId),
    Group(GroupId),
    /// By its place.
    Workspace(usize),
}

/// What the user is dragging.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dragged {
    Tab(TabId),
    Group(GroupId),
}

/// The part of a tab's menu that is shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Part {
    #[default]
    Main,
    Groups,
    Workspaces,
}

/// What the user does with the arrangement.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Do {
    /// Opens a menu, at a point or where its thing is.
    Menu(Of, Option<Point>),
    Part(Part),
    Pin(TabId, bool),
    Mute(TabId),
    Duplicate(TabId),
    Sleep(TabId),
    Close(TabId),
    CloseOthers(TabId),
    Reopen,
    NewGroup(TabId),
    ToGroup(TabId, GroupId),
    LeaveGroup(TabId),
    ToWorkspace(TabId, usize),
    ToNewWorkspace(TabId),
    Nudge(TabId, bool),
    /// The pointer went down on a tab or a group: it may be dragged from here on.
    Grab(Dragged, Point),
    Drop(Dragged, Target),
    /// To a window of its own, or to the other one the user used last.
    ToWindow(Dragged, bool),
    /// Let go outside the window.
    Tear(Dragged),
    /// Opens the panel that names it.
    Name(Of),
    Fold(GroupId),
    Ungroup(GroupId),
    CloseGroup(GroupId),
    AddWorkspace,
    MoveWorkspace(usize, usize),
    ShowWorkspace(usize),
    /// Removes a workspace, after asking about its tabs if it has any.
    AskRemove(usize),
    Remove(usize, bool),
}

/// Where a dragged tab goes.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Target {
    Spot(Spot),
    Workspace(usize),
}

/// Something in the list of tabs, as it was drawn in this frame.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Item {
    Pin(TabId),
    Group(GroupId),
    Tab(TabId, Option<GroupId>),
    Dot(usize),
}

/// Where things of the list are, for menus and for what is dragged.
#[derive(Debug, Default)]
pub struct Places {
    pub items: Vec<(Rect, Item)>,
    /// Where tabs are pinned.
    pub pins: Rect,
    /// Where the list is, with the room around it that counts as it.
    pub list: Rect,
    /// The list goes from left to right.
    pub across: bool,
    /// Where what is in sight of the list starts and ends, and how far it can be scrolled.
    pub ends: (f32, f32),
    pub max_scroll: f32,
    /// Where the name of the workspace is.
    pub header: Rect,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Menu {
    pub of: Of,
    pub part: Part,
    pub at: Option<Point>,
    /// The row the keyboard or the pointer is on.
    pub hover: Option<usize>,
    /// The first row in sight, where not all are.
    top: usize,
    /// The keyboard chose the row: it comes in sight.
    keys: bool,
}

/// The panel that names a group or a workspace.
#[derive(Debug, Clone, PartialEq)]
pub struct Naming {
    pub of: Of,
    /// Its name before, and its colour.
    old: String,
    color: Option<GroupColor>,
    /// It has just opened, and takes the keyboard.
    fresh: bool,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Drag {
    pub what: Dragged,
    from: Point,
    pub moving: bool,
}

#[derive(Debug, Default)]
pub struct Arrange {
    pub menu: Option<Menu>,
    pub naming: Option<Naming>,
    /// The workspace whose removal is asked about, and whether that has just begun.
    pub removing: Option<(usize, bool)>,
    pub drag: Option<Drag>,
    /// Whether another window is open to move tabs to, looked up as a menu opens.
    pub other_window: bool,
    pub places: Places,
}

impl Arrange {
    /// Whether something of it is open that keys are for.
    pub fn is_open(&self) -> bool {
        self.menu.is_some() || self.naming.is_some() || self.removing.is_some() || self.drag.is_some_and(|d| d.moving)
    }
}

/// How a group's colour looks.
pub fn color(p: &Palette, c: GroupColor) -> Color {
    match c.number() {
        0 => p.text_tertiary,
        n => p.monogram[(n - 1) % p.monogram.len()],
    }
}

// ---------------------------------------------------------------------------------------
// Menus

#[derive(Debug, Clone, PartialEq)]
pub struct Row {
    pub label: String,
    icon: Option<Icon>,
    color: Option<GroupColor>,
    pub act: Do,
}

fn row(label: impl Into<String>, icon: Icon, act: Do) -> Row {
    Row { label: label.into(), icon: Some(icon), color: None, act }
}

impl Menu {
    /// What is in it; nothing if what it is of is gone.
    pub fn rows(&self, shell: &Shell) -> Vec<Row> {
        let b = &shell.browser;
        let ws = b.workspace();
        match self.of {
            Of::Tab(t) => {
                let Some(tab) = b.tab(t) else { return Vec::new() };
                let mut rows = Vec::new();
                match self.part {
                    Part::Main => {
                        let pinned = b.is_essential(t);
                        rows.push(row(if pinned { "Unpin Tab" } else { "Pin Tab" }, Icon::Pin, Do::Pin(t, !pinned)));
                        let (label, icon) = if tab.muted { ("Unmute Tab", Icon::Volume) } else { ("Mute Tab", Icon::VolumeOff) };
                        rows.push(row(label, icon, Do::Mute(t)));
                        rows.push(row("Duplicate Tab", Icon::Copy, Do::Duplicate(t)));
                        if b.can_sleep(t) {
                            rows.push(row("Put to Sleep", Icon::Moon, Do::Sleep(t)));
                        }
                        rows.push(row("Move to Group", Icon::Folder, Do::Part(Part::Groups)));
                        if tab.group.is_some() {
                            rows.push(row("Take Out of Group", Icon::ArrowLeft, Do::LeaveGroup(t)));
                        }
                        rows.push(row("Move to Workspace", Icon::Layers, Do::Part(Part::Workspaces)));
                        if !shell.private && !pinned {
                            rows.extend(window_rows(shell, Dragged::Tab(t)));
                        }
                        rows.push(row(if pinned { "Unpin and Close Tab" } else { "Close Tab" }, Icon::X, Do::Close(t)));
                        if b.can_reopen() {
                            rows.push(row("Reopen Closed Tab", Icon::History, Do::Reopen));
                        }
                        if ws.tabs.iter().any(|o| o.id != t) {
                            rows.push(row("Close Other Tabs", Icon::X, Do::CloseOthers(t)));
                        }
                    }
                    Part::Groups => {
                        rows.push(row("Back", Icon::ArrowLeft, Do::Part(Part::Main)));
                        let others = ws.groups.iter().filter(|g| tab.group != Some(g.id));
                        rows.extend(others.map(|g| Row {
                            label: g.name.clone(),
                            icon: None,
                            color: Some(g.color),
                            act: Do::ToGroup(t, g.id),
                        }));
                        rows.push(row("New Group", Icon::Plus, Do::NewGroup(t)));
                    }
                    Part::Workspaces => {
                        rows.push(row("Back", Icon::ArrowLeft, Do::Part(Part::Main)));
                        let others = b.workspaces.iter().enumerate().filter(|(i, _)| *i != b.active_workspace);
                        rows.extend(others.map(|(i, w)| row(w.name.clone(), Icon::Layers, Do::ToWorkspace(t, i))));
                        rows.push(row("New Workspace", Icon::Plus, Do::ToNewWorkspace(t)));
                    }
                }
                rows
            }
            Of::Group(g) => {
                let Some(group) = ws.group(g) else { return Vec::new() };
                let (label, icon) = if group.collapsed { ("Unfold", Icon::ChevronDown) } else { ("Fold", Icon::ChevronRight) };
                let mut rows = vec![
                    row("Name and Colour…", Icon::Folder, Do::Name(self.of)),
                    row(label, icon, Do::Fold(g)),
                    row("Ungroup", Icon::ArrowLeft, Do::Ungroup(g)),
                    row("Close Group", Icon::X, Do::CloseGroup(g)),
                ];
                if !shell.private {
                    rows.extend(window_rows(shell, Dragged::Group(g)));
                }
                rows
            }
            Of::Workspace(i) => {
                let n = b.workspaces.len();
                if i >= n {
                    return Vec::new();
                }
                if self.part != Part::Main {
                    let mut rows = vec![row("Back", Icon::ArrowLeft, Do::Part(Part::Main))];
                    let others = b.workspaces.iter().enumerate().filter(|(i, _)| *i != b.active_workspace);
                    rows.extend(others.map(|(i, w)| row(w.name.clone(), Icon::Layers, Do::ShowWorkspace(i))));
                    return rows;
                }
                let mut rows = vec![row("Rename…", Icon::Layers, Do::Name(self.of))];
                if n > 1 {
                    rows.push(row("Go to Workspace", Icon::ArrowRight, Do::Part(Part::Workspaces)));
                }
                if i > 0 {
                    rows.push(row("Move Left", Icon::ArrowLeft, Do::MoveWorkspace(i, i - 1)));
                }
                if i + 1 < n {
                    rows.push(row("Move Right", Icon::ArrowRight, Do::MoveWorkspace(i, i + 1)));
                }
                rows.push(row("New Workspace", Icon::Plus, Do::AddWorkspace));
                if n > 1 {
                    rows.push(row("Remove…", Icon::Trash, Do::AskRemove(i)));
                }
                rows
            }
        }
    }

    pub fn step(&mut self, by: i32, rows: usize) {
        self.keys = true;
        let n = rows.max(1) as i32;
        self.hover = Some(self.hover.map_or(if by > 0 { 0 } else { n - 1 }, |h| (h as i32 + by).rem_euclid(n)) as usize);
    }
}

/// Asks for a thing's menu where the user wants it: the right button, or the keyboard's own
/// key for menus while the thing has its focus.
pub fn wants_menu(ui: &Ui, resp: &Response, of: Of, r: Rect, actions: &mut Vec<Action>) {
    let at = match ui.input.mouse {
        Some(m) if resp.hovered && ui.input.other_buttons.contains(&(2, true)) => m,
        _ if resp.focused && ui.input.menu => Point::new(r.x, r.bottom()),
        _ => return,
    };
    actions.push(Action::Arrange(Do::Menu(of, Some(at))));
}

/// Where a thing was drawn; if it wasn't, under the top of the window.
fn place_of(shell: &Shell, of: Of, w: f32) -> Rect {
    let p = &shell.arrange.places;
    let is = |i: &Item| match (*i, of) {
        (Item::Pin(t) | Item::Tab(t, _), Of::Tab(o)) => t == o,
        (Item::Group(g), Of::Group(o)) => g == o,
        (Item::Dot(d), Of::Workspace(o)) => d == o,
        _ => false,
    };
    if of == Of::Workspace(shell.browser.active_workspace) && p.header.w > 0.0 {
        return p.header;
    }
    let top = crate::tokens::Sizes::DEFAULT.titlebar;
    p.items.iter().find(|(_, i)| is(i)).map_or(Rect::new((w * 0.5 - 120.0).round(), top, 0.0, top), |(r, _)| *r)
}

/// A panel that floats over the window. Returns whether the user pressed beside it.
fn float(ui: &mut Ui, key: &str, r: Rect, full: Rect) -> bool {
    let tk = ui.theme.tokens;
    let p = *ui.theme.p();
    let beside = ui.block(id((key, "scrim")), full);
    let other = beside.hovered && ui.input.other_buttons.iter().any(|b| b.1);
    ui.quad(Quad::shadow(r.translate(0.0, 6.0), tk.radius.md, 16.0, p.shadow));
    ui.panel(r, p.bg_elevated, tk.radius.md, p.border_strong);
    ui.block(id((key, "panel")), r);
    beside.press_started || other
}

fn menu(ui: &mut Ui, shell: &mut Shell, w: f32, h: f32, actions: &mut Vec<Action>) {
    let Some(menu) = shell.arrange.menu.clone() else { return };
    let rows = menu.rows(shell);
    let tk = ui.theme.tokens;
    let p = *ui.theme.p();
    let style = tk.type_.body;
    let (row_h, pad, icon) = (tk.size.palette_row - tk.space.s2, tk.space.s1, tk.icon.size);
    let widest = rows.iter().map(|r| ui.measure(&style, &r.label).width).fold(0.0f32, f32::max).min(280.0);
    let more = icon + tk.space.s2;
    let mw = (widest + 2.0 * more + 2.0 * tk.space.s3 + 2.0 * pad).ceil();
    // Where not all fit, the wheel and the keyboard scroll. A short one goes with the wheel.
    let most = (((h - 2.0 * tk.space.s2 - 2.0 * pad) / row_h) as usize).max(1);
    let turned = ui.input.scroll;
    if rows.is_empty() || turned != 0.0 && rows.len() <= most {
        shell.arrange.menu = None;
        return;
    }
    let mut first = if turned < 0.0 { menu.top.saturating_sub(1) } else { menu.top + usize::from(turned > 0.0) };
    if let Some(o) = menu.hover.filter(|_| menu.keys) {
        first = first.min(o).max((o + 1).saturating_sub(most));
    }
    let first = first.min(rows.len().saturating_sub(most));
    let mh = rows.len().min(most) as f32 * row_h + 2.0 * pad;
    let anchor = place_of(shell, menu.of, w);
    let at = menu.at.unwrap_or(Point::new(anchor.x, anchor.bottom()));
    let r = Rect::new(at.x.min(w - mw).max(0.0).round(), at.y.min(h - mh).max(0.0).round(), mw, mh);
    let gone = float(ui, "tabmenu", r, Rect::new(0.0, 0.0, w, h));
    let mut hover = menu.hover;
    for (n, (i, row)) in rows.iter().enumerate().skip(first).take(most).enumerate() {
        let rr = Rect::new(r.x + pad, r.y + pad + n as f32 * row_h, r.w - 2.0 * pad, row_h);
        let resp = ui.interact(id(("tabmenu.row", i)), rr, false);
        if resp.hovered && ui.input.mouse_moved || turned != 0.0 && ui.input.mouse.is_some_and(|m| rr.contains(m)) {
            hover = Some(i);
        }
        let on = hover == Some(i);
        if on {
            ui.fill(rr, p.bg_hover, tk.radius.sm);
        }
        let under = if on { p.bg_hover } else { p.bg_elevated };
        let ir = Rect::new(rr.x + tk.space.s2, rr.y, icon, rr.h);
        if let Some(c) = row.color {
            dot(ui, ir, color(&p, c));
        } else if let Some(icon) = row.icon {
            ui.icon(icon, ir, p.text_primary, tk.icon.rest_opacity, under);
        }
        let lr = Rect::new(ir.right() + tk.space.s2, rr.y, widest.ceil() + tk.space.s2, rr.h);
        ui.label(&style, &row.label, lr, p.text_primary, Align::Start, Some(under));
        if matches!(row.act, Do::Part(part) if part != Part::Main) {
            let cr = Rect::new(rr.right() - icon - tk.space.s1, rr.y, icon, rr.h);
            ui.icon(Icon::ChevronRight, cr, p.text_primary, tk.icon.rest_opacity * 0.8, under);
        }
        if resp.clicked {
            actions.push(Action::Arrange(row.act));
        }
    }
    if let Some(m) = &mut shell.arrange.menu {
        (m.hover, m.top, m.keys) = (hover, first, false);
    }
    if gone {
        shell.arrange.menu = None;
        ui.wants_redraw = true;
    }
}

/// Leaves what is open. The name and the colour are again what they were.
pub fn cancel(shell: &mut Shell) {
    if let Some(n) = shell.arrange.naming.take() {
        rename(shell, n.of, &n.old);
        if let (Of::Group(g), Some(c)) = (n.of, n.color)
            && let Some(g) = shell.browser.group_mut(g)
        {
            g.color = c;
        }
    }
    shell.arrange.removing = None;
}

fn rename(shell: &mut Shell, of: Of, name: &str) {
    match of {
        Of::Group(g) => shell.browser.rename_group(g, name),
        Of::Workspace(i) => shell.browser.rename_workspace(i, name),
        Of::Tab(_) => {}
    }
}

/// The dot that says a group's colour.
pub fn dot(ui: &mut Ui, r: Rect, c: Color) {
    let s = ui.theme.tokens.space.s2;
    let c0 = r.center();
    ui.fill(Rect::new((c0.x - s * 0.5).round(), (c0.y - s * 0.5).round(), s, s), c, ui.theme.tokens.radius.full);
}

// ---------------------------------------------------------------------------------------
// Names and colours

fn naming(ui: &mut Ui, shell: &mut Shell, w: f32, h: f32) {
    let Some(n) = shell.arrange.naming.clone() else { return };
    let b = &shell.browser;
    let (name, chosen) = match n.of {
        Of::Group(g) => match b.workspace().group(g) {
            Some(g) => (g.name.clone(), Some(g.color)),
            None => return shell.arrange.naming = None,
        },
        Of::Workspace(i) => match b.workspaces.get(i) {
            Some(w) => (w.name.clone(), None),
            None => return shell.arrange.naming = None,
        },
        Of::Tab(_) => return shell.arrange.naming = None,
    };
    let tk = ui.theme.tokens;
    let p = *ui.theme.p();
    let (pad, line, sw) = (tk.space.s3, tk.space.s8, tk.space.s6);
    let pw = (GroupColor::ALL.len() as f32 * (sw + tk.space.s2) - tk.space.s2 + 2.0 * pad).max(240.0);
    let ph = line + 2.0 * pad + tk.space.s3 + line + if chosen.is_some() { sw + tk.space.s3 } else { 0.0 };
    let at = place_of(shell, n.of, w);
    let y = if at.bottom() + tk.space.s1 + ph <= h { at.bottom() + tk.space.s1 } else { at.y - tk.space.s1 - ph };
    let r = Rect::new(at.x.min(w - pw - tk.space.s1).max(0.0).round(), y.max(0.0).round(), pw, ph);
    let key = id("naming.field");
    if n.fresh {
        ui.state.fields.remove(&key);
        (ui.state.focus, ui.state.focus_visible) = (Some(key), true);
        if let Some(n) = &mut shell.arrange.naming {
            n.fresh = false;
        }
    }
    ui.forget_focus_order();
    let mut done = float(ui, "naming", r, Rect::new(0.0, 0.0, w, h));
    let x = r.x + pad;
    let mut y = r.y + pad;
    let out = text_field(ui, key, Rect::new(x, y, pw - 2.0 * pad, line), &name, text_field::Options { hint: "Name", ..Default::default() });
    if out.cancelled {
        cancel(shell);
    } else if let Some(new) = out.changed {
        rename(shell, n.of, &new);
    }
    done |= out.cancelled || out.entered;
    y += line + tk.space.s3;
    if let (Some(chosen), Of::Group(g)) = (chosen, n.of) {
        for (i, c) in GroupColor::ALL.into_iter().enumerate() {
            let cr = Rect::new(x + i as f32 * (sw + tk.space.s2), y, sw, sw);
            let resp = ui.interact(id(("naming.color", i)), cr, true);
            let fill = color(&p, c);
            ui.fill(cr.inset(2.0 - 2.0 * resp.hover_t), fill, tk.radius.full);
            if c == chosen {
                ui.icon(Icon::Check, cr.inset(tk.space.s1), p.bg_elevated, 1.0, fill);
            }
            if resp.focused {
                ui.focus_ring(cr, tk.radius.full.min(sw * 0.5));
            }
            if resp.hovered || resp.focused {
                shell.tip = Some((c.name().into(), None, cr));
            }
            if resp.clicked
                && let Some(g) = shell.browser.group_mut(g)
            {
                g.color = c;
            }
        }
        y += sw + tk.space.s3;
    }
    let bw = widgets::button_width(ui, "Done");
    done |= widgets::button(ui, id("naming.done"), Rect::new(r.right() - pad - bw, y, bw, line), "Done", false, true);
    if done {
        shell.arrange.naming = None;
        ui.state.focus = None;
        ui.state.focus_visible = false;
        ui.wants_redraw = true;
    }
}

// ---------------------------------------------------------------------------------------
// The question before a workspace goes

fn removing(ui: &mut Ui, shell: &mut Shell, w: f32, h: f32, actions: &mut Vec<Action>) {
    let Some((i, fresh)) = shell.arrange.removing else { return };
    let b = &shell.browser;
    let (Some(gone), Some(to)) = (b.workspaces.get(i), b.neighbour(i)) else { return shell.arrange.removing = None };
    let n = gone.tabs.len();
    let tabs = if n == 1 { "tab".to_string() } else { format!("{n} tabs") };
    let short = |s: &str| if s.chars().count() > 24 { s.chars().take(23).chain(['…']).collect() } else { s.to_string() };
    let head = format!("Remove “{}”?", short(&gone.name));
    let what = format!("Its {tabs} can go to “{}”, or close.", short(&b.workspaces[to].name));
    let tk = ui.theme.tokens;
    let p = *ui.theme.p();
    let full = Rect::new(0.0, 0.0, w, h);
    ui.fill(full, p.scrim, 0.0);
    let (pad, line) = (tk.space.s6, tk.space.s8);
    let (heading, body) = (tk.type_.heading, tk.type_.body);
    let close = if n == 1 { "Close tab" } else { "Close tabs" };
    let keep = if n == 1 { "Move tab" } else { "Move tabs" };
    let widths = ["Cancel", close, keep].map(|l| widgets::button_width(ui, l));
    let wide = ui.measure(&body, &what).width.max(ui.measure(&heading, &head).width).max(widths.iter().sum::<f32>() + 2.0 * tk.space.s2);
    let pw = (wide.ceil() + 2.0 * pad).max(360.0).min(w - tk.space.s4);
    let ph = 2.0 * pad + heading.line_height + tk.space.s2 + body.line_height + tk.space.s6 + line;
    let r = Rect::new(((w - pw) * 0.5).round(), (h * 0.2).round(), pw, ph);
    ui.forget_focus_order();
    let mut done = float(ui, "removing", r, full);
    let (x, inner) = (r.x + pad, pw - 2.0 * pad);
    ui.label(&heading, &head, Rect::new(x, r.y + pad, inner, heading.line_height), p.text_primary, Align::Start, Some(p.bg_elevated));
    let y = r.y + pad + heading.line_height + tk.space.s2;
    ui.label(&body, &what, Rect::new(x, y, inner, body.line_height), p.text_secondary, Align::Start, Some(p.bg_elevated));
    let first = id("removing.keep");
    if fresh {
        (ui.state.focus, ui.state.focus_visible) = (Some(first), true);
        shell.arrange.removing = Some((i, false));
    }
    let y = r.bottom() - pad - line;
    let mut right = r.right() - pad;
    // (In the order of the keyboard: what loses nothing comes first.)
    for (key, label, bw, act) in [
        (first, keep, widths[2], Some(Do::Remove(i, true))),
        (id("removing.close"), close, widths[1], Some(Do::Remove(i, false))),
        (id("removing.cancel"), "Cancel", widths[0], None),
    ] {
        right -= bw;
        if widgets::button(ui, key, Rect::new(right, y, bw, line), label, key == first, true) {
            actions.extend(act.map(Action::Arrange));
            done = true;
        }
        right -= tk.space.s2;
    }
    if done {
        shell.arrange.removing = None;
        ui.state.focus = None;
        ui.state.focus_visible = false;
        ui.wants_redraw = true;
    }
}

// ---------------------------------------------------------------------------------------
// Dragging

/// How the place is shown that a dragged tab goes to.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Mark {
    /// Between two things.
    Line(Rect),
    /// Into something.
    Around(Rect),
}

/// Where a dragged tab or group goes if let go at `m`.
fn aim(places: &Places, ws: &Workspace, shown: usize, what: Dragged, m: Point) -> Option<(Target, Mark)> {
    let dots = places.items.iter().filter_map(|(r, i)| if let Item::Dot(d) = i { Some((*r, *d)) } else { None });
    if let Some((r, d)) = dots.clone().find(|(r, d)| r.contains(m) && *d != shown) {
        return Some((Target::Workspace(d), Mark::Around(r)));
    }
    let to = |spot, mark| Some((Target::Spot(spot), mark));
    if places.pins.contains(m) {
        if matches!(what, Dragged::Group(_)) {
            return None;
        }
        let pins: Vec<(Rect, TabId)> =
            places.items.iter().filter_map(|(r, i)| if let Item::Pin(t) = i { Some((*r, *t)) } else { None }).collect();
        let line = |x: f32, r: Rect| Mark::Line(Rect::new(x - 1.0, r.y, 2.0, r.h));
        // (Above the first row counts as in it, and below the last one too.)
        let y = pins.first().zip(pins.last()).map_or(m.y, |(a, z)| m.y.max(a.0.y).min(z.0.bottom() - 1.0));
        if let Some((r, t)) = pins.iter().find(|(r, _)| y < r.bottom() && m.x < r.center().x || y < r.y) {
            return to(Spot::Pinned { before: Some(*t) }, line(r.x - 3.0, *r));
        }
        let mark = pins.last().map_or(Mark::Around(places.pins.inset(2.0)), |(r, _)| line(r.right() + 3.0, *r));
        return to(Spot::Pinned { before: None }, mark);
    }
    if !places.list.contains(m) {
        return None;
    }
    // Along the list: where the pointer is, where something starts, ends and is half.
    let across = places.across;
    let at = if across { m.x } else { m.y };
    let span = |r: Rect| if across { (r.x, r.right()) } else { (r.y, r.bottom()) };
    let line = |r: Rect, at: f32| Mark::Line(if across { Rect::new(at - 1.0, r.y, 2.0, r.h) } else { Rect::new(r.x, at - 1.0, r.w, 2.0) });
    let last_in = |g: GroupId| ws.tabs.iter().rposition(|t| t.group == Some(g));
    if matches!(what, Dragged::Group(_)) {
        // Only between top-level tabs and groups (never inside a group).
        let mut end = None;
        let mut i = 0;
        while i < places.items.len() {
            let (r, item) = places.items[i];
            i += 1;
            match item {
                Item::Tab(t, None) => {
                    let (start, stop) = span(r);
                    if at < (start + stop) * 0.5 {
                        return to(Spot::List { before: Some(t), group: None }, line(r, start - 1.0));
                    }
                    end = Some((r, stop, ws.tabs.iter().position(|o| o.id == t)));
                }
                Item::Group(g) | Item::Tab(_, Some(g)) => {
                    let mut last_r = r;
                    while let Some(&(nr, Item::Tab(_, Some(ng)))) = places.items.get(i)
                        && ng == g
                    {
                        last_r = nr;
                        i += 1;
                    }
                    let (start, stop) = (span(r).0, span(last_r).1);
                    if at < (start + stop) * 0.5 {
                        let first = ws.tabs.iter().find(|t| t.group == Some(g)).map(|t| t.id);
                        return to(Spot::List { before: first, group: None }, line(r, start - 1.0));
                    }
                    end = Some((last_r, stop, last_in(g)));
                }
                Item::Pin(_) | Item::Dot(_) => {}
            }
        }
        let Some((r, stop, idx)) = end else { return to(Spot::List { before: None, group: None }, Mark::Around(places.list)) };
        let before = idx.and_then(|idx| ws.tabs.get(idx + 1)).map(|t| t.id);
        return to(Spot::List { before, group: None }, line(r, stop + 1.0));
    }
    let last_of = |g: GroupId| ws.tabs.iter().rev().find(|t| t.group == Some(g) && ws.is_shown(t)).map(|t| t.id);
    // The last one before the pointer: where it ends, and its last tab in the list.
    let mut end = None;
    for (r, item) in &places.items {
        let (start, stop) = span(*r);
        match *item {
            Item::Group(g) => {
                let first = ws.tabs.iter().find(|t| t.group == Some(g)).map(|t| t.id);
                if at < start + (stop - start) * 0.25 {
                    return to(Spot::List { before: first, group: None }, line(*r, start - 1.0));
                }
                if at < stop {
                    let folded = ws.group(g).is_some_and(|g| g.collapsed);
                    return to(Spot::List { before: first.filter(|_| !folded), group: Some(g) }, Mark::Around(*r));
                }
                end = Some((*r, stop, last_in(g), None));
            }
            Item::Tab(t, group) => {
                if at < (start + stop) * 0.5 {
                    return to(Spot::List { before: Some(t), group }, line(*r, start - 1.0));
                }
                if at < stop
                    && let Some(g) = group.filter(|g| last_of(*g) == Some(t))
                {
                    return to(Spot::List { before: None, group: Some(g) }, line(*r, stop + 1.0));
                }
                let own = ws.tabs.iter().position(|o| o.id == t);
                end = Some(match group {
                    // (The rest of its group is out of sight.)
                    Some(g) if last_of(g) != Some(t) => (*r, stop, own, group),
                    Some(g) => (*r, stop, last_in(g), None),
                    None => (*r, stop, own, None),
                });
            }
            Item::Pin(_) | Item::Dot(_) => {}
        }
    }
    let Some((r, stop, i, group)) = end else { return to(Spot::List { before: None, group: None }, Mark::Around(places.list)) };
    let before = i.and_then(|i| ws.tabs.get(i + 1)).map(|t| t.id);
    to(Spot::List { before, group }, line(r, stop + 1.0))
}

fn dragging(ui: &mut Ui, shell: &mut Shell, w: f32, h: f32, actions: &mut Vec<Action>) {
    enum Ghost {
        Tab { url: String, title: String },
        Group { name: String, color: GroupColor },
    }
    let Some(mut drag) = shell.arrange.drag else { return };
    let exists = match drag.what {
        Dragged::Tab(t) => shell.browser.tab(t).is_some(),
        Dragged::Group(g) => shell.browser.workspace().group(g).is_some(),
    };
    if !exists {
        shell.arrange.drag = None;
        return;
    }
    let m = ui.input.mouse;
    if let Some(m) = m
        && !drag.moving
        && ui.input.down
        && (m.x - drag.from.x).abs().max((m.y - drag.from.y).abs()) > SLACK
    {
        drag.moving = true;
        shell.arrange.drag = Some(drag);
    }
    if !drag.moving {
        if !ui.input.down {
            shell.arrange.drag = None;
        }
        return;
    }
    let ghost = match drag.what {
        Dragged::Tab(t) => {
            let Some(tab) = shell.browser.tab(t) else { return shell.arrange.drag = None };
            Ghost::Tab { url: tab.url().to_string(), title: tab.title.clone() }
        }
        Dragged::Group(g) => {
            let Some(group) = shell.browser.workspace().group(g) else { return shell.arrange.drag = None };
            Ghost::Group { name: group.name.clone(), color: group.color }
        }
    };
    let there = m.and_then(|m| aim(&shell.arrange.places, shell.browser.workspace(), shell.browser.active_workspace, drag.what, m));
    // Nothing under it reacts, pages least of all.
    ui.block(id("drag.scrim"), Rect::new(0.0, 0.0, w, h));
    if !ui.input.down {
        shell.arrange.drag = None;
        ui.wants_redraw = true;
        if ui.input.released {
            let outside = m.is_some_and(|m| !Rect::new(0.0, 0.0, w, h).contains(m));
            match there {
                _ if outside && !shell.private => actions.push(Action::Arrange(Do::Tear(drag.what))),
                Some((to, _)) => actions.push(Action::Arrange(Do::Drop(drag.what, to))),
                None => {}
            }
        }
        return;
    }
    let Some(m) = m else { return };
    ui.cursor = CursorKind::Grabbing;
    let tk = ui.theme.tokens;
    let p = *ui.theme.p();
    match there {
        Some((_, Mark::Line(r))) => ui.fill(r, p.accent, 1.0),
        Some((_, Mark::Around(r))) => ui.quad(Quad::rect(r, p.accent.fade(0.12)).radius(tk.radius.md).border(2.0, p.accent)),
        None => {}
    }
    // At the ends of the list more of it comes.
    let places = &shell.arrange.places;
    let (from, to) = places.ends;
    let at = if places.across { m.x } else { m.y };
    if places.list.contains(m) && (from..=to).contains(&at) {
        let by = if at < from + tk.space.s6 {
            -tk.space.s2
        } else if at > to - tk.space.s6 {
            tk.space.s2
        } else {
            0.0
        };
        let new = (shell.list_scroll + by).clamp(0.0, places.max_scroll);
        if new != shell.list_scroll {
            shell.list_scroll = new;
            ui.wants_redraw = true;
        }
    }
    // The tab or group, at the pointer.
    ui.set_layer(ui.layer() + 1);
    let style = tk.type_.title;
    let label = match &ghost {
        Ghost::Tab { title, .. } => title.as_str(),
        Ghost::Group { name, .. } => name.as_str(),
    };
    let tw = ui.measure(&style, label).width.min(160.0).ceil();
    let r = Rect::new((m.x + tk.space.s2).round(), (m.y + tk.space.s2).round(), tw + tk.icon.size + tk.space.s6, tk.size.tab);
    let bg = if there.is_some() { p.bg_elevated } else { p.bg_surface };
    ui.quad(Quad::shadow(r.translate(0.0, 4.0), tk.radius.md, 12.0, p.shadow));
    ui.panel(r, bg, tk.radius.md, p.border_strong);
    let icon_r = Rect::new(r.x + tk.space.s2, r.y + (r.h - tk.icon.size) * 0.5, tk.icon.size, tk.icon.size);
    match &ghost {
        Ghost::Tab { url, .. } => crate::chrome::favicon(ui, url, icon_r, bg, 1.0),
        Ghost::Group { color: c, .. } => dot(ui, icon_r, color(&p, *c)),
    }
    ui.label(&style, label, Rect::new(icon_r.right() + tk.space.s2, r.y, tw, r.h), p.text_primary, Align::Start, Some(bg));
    ui.set_layer(ui.layer() - 1);
}

/// Draws what is open of it, over everything but the palette.
pub fn draw(ui: &mut Ui, shell: &mut Shell, w: f32, h: f32, actions: &mut Vec<Action>) {
    menu(ui, shell, w, h, actions);
    naming(ui, shell, w, h);
    removing(ui, shell, w, h, actions);
    dragging(ui, shell, w, h, actions);
}

// ---------------------------------------------------------------------------------------

fn name(shell: &mut Shell, of: Of) {
    let b = &shell.browser;
    let old = match of {
        Of::Group(g) => b.workspace().group(g).map(|g| g.name.clone()),
        Of::Workspace(i) => b.workspaces.get(i).map(|w| w.name.clone()),
        Of::Tab(_) => None,
    };
    let color = if let Of::Group(g) = of { b.workspace().group(g).map(|g| g.color) } else { None };
    shell.arrange.naming = old.map(|old| Naming { of, old, color, fresh: true });
}

/// Does what the user chose.
pub fn apply(shell: &mut Shell, what: Do) {
    if let Do::Part(part) = what {
        if let Some(m) = &mut shell.arrange.menu {
            (m.part, m.hover, m.keys) = (part, Some(0), true);
        }
        return;
    }
    if !matches!(what, Do::Grab(..)) {
        shell.arrange.menu = None;
    }
    let b = &mut shell.browser;
    match what {
        Do::Menu(of, at) => {
            shell.arrange.naming = None;
            shell.arrange.menu = Some(Menu { of, part: Part::Main, at, hover: None, top: 0, keys: false });
        }
        Do::Part(_) => {}
        Do::Pin(t, on) => {
            b.set_pinned(t, on);
            if on {
                shell.settings.set("layout.pinned", "1");
            }
        }
        Do::Mute(t) => {
            if let Some(t) = b.tab_mut(t) {
                t.muted = !t.muted;
            }
        }
        Do::Duplicate(t) => b.duplicate(t),
        Do::Reopen => drop(b.reopen_closed()),
        Do::Sleep(t) => b.put_to_sleep(t),
        Do::Close(t) => {
            b.set_pinned(t, false);
            b.close_tab(t);
        }
        Do::CloseOthers(t) => b.close_others(t),
        Do::NewGroup(t) => {
            if let Some(g) = b.new_group(t) {
                name(shell, Of::Group(g));
            }
        }
        Do::ToGroup(t, g) => b.move_tab(t, Spot::List { before: None, group: Some(g) }),
        Do::LeaveGroup(t) => b.leave_group(t),
        Do::ToWorkspace(t, i) | Do::Drop(Dragged::Tab(t), Target::Workspace(i)) => b.move_to_workspace(t, i),
        Do::Drop(Dragged::Group(g), Target::Workspace(i)) => b.move_group_to_workspace(g, i),
        Do::ToNewWorkspace(t) => {
            if let Some(i) = b.add_workspace() {
                b.move_to_workspace(t, i);
                name(shell, Of::Workspace(i));
            }
        }
        Do::Nudge(t, down) => b.nudge(t, down),
        Do::Grab(what, from) => shell.arrange.drag = Some(Drag { what, from, moving: false }),
        Do::Drop(Dragged::Tab(t), Target::Spot(spot)) => b.move_tab(t, spot),
        Do::Drop(Dragged::Group(g), Target::Spot(Spot::List { before, group: None })) => b.move_group(g, before),
        Do::Drop(Dragged::Group(_), Target::Spot(_)) => {}
        // (The application's, which has the profile.)
        Do::ToWindow(..) | Do::Tear(_) => {}
        Do::Name(of) => name(shell, of),
        Do::Fold(g) => b.toggle_group(g),
        Do::Ungroup(g) => b.ungroup(g),
        Do::CloseGroup(g) => b.close_group(g),
        Do::AddWorkspace => {
            if let Some(i) = b.add_workspace() {
                let url = shell.new_tab_url();
                shell.browser.show_something(i, &url);
                shell.browser.switch_workspace(i);
                shell.list_scroll = 0.0;
                name(shell, Of::Workspace(i));
            }
        }
        Do::MoveWorkspace(from, to) => b.move_workspace(from, to),
        Do::ShowWorkspace(i) => {
            b.switch_workspace(i);
            shell.list_scroll = 0.0;
        }
        Do::AskRemove(i) => match b.workspaces.get(i) {
            Some(w) if w.tabs.is_empty() => b.remove_workspace(i, false),
            Some(_) if b.workspaces.len() > 1 => shell.arrange.removing = Some((i, true)),
            _ => {}
        },
        Do::Remove(i, keep) => {
            b.remove_workspace(i, keep);
            shell.list_scroll = 0.0;
        }
    }
}

/// The menu's ways to another window.
fn window_rows(shell: &Shell, what: Dragged) -> Vec<Row> {
    let mut rows = vec![row("Move to New Window", Icon::ArrowRight, Do::ToWindow(what, false))];
    if shell.arrange.other_window {
        rows.push(row("Move to Other Window", Icon::ArrowRight, Do::ToWindow(what, true)));
    }
    rows
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use oxide_core::Browser;
    use oxide_gfx::{Scene, TextSystem};

    use super::*;
    use crate::tokens::ThemeMode;
    use crate::ui::{Input, UiState};

    struct Harness {
        shell: Shell,
        scene: Scene,
        text: TextSystem,
        input: Input,
        state: UiState,
    }

    impl Harness {
        fn new(side: &str) -> Self {
            let mut shell = Shell::with_browser(ThemeMode::Dark, Browser::with_demo_session());
            shell.reduced_motion = true;
            shell.settings.set("layout.tabs", side);
            shell.settings.set("layout.side-open", "1");
            let mut h =
                Self { shell, scene: Scene::default(), text: TextSystem::new(), input: Input::default(), state: UiState::default() };
            for _ in 0..3 {
                h.act();
            }
            h
        }

        fn act(&mut self) {
            let mut actions = Vec::new();
            let mut ui = Ui::new(&mut self.scene, &mut self.text, self.shell.theme(), &self.input, &mut self.state, Instant::now());
            crate::chrome::build(&mut ui, &mut self.shell, 1600.0, 800.0, &mut actions);
            ui.finish();
            self.input.end_frame();
            for a in actions {
                self.shell.apply(a, Instant::now());
            }
        }

        fn hover(&mut self, at: Point) {
            (self.input.mouse, self.input.mouse_moved) = (Some(at), true);
            self.act();
            self.act();
        }

        fn click(&mut self, at: Point) {
            self.hover(at);
            (self.input.down, self.input.pressed) = (true, true);
            self.act();
            (self.input.down, self.input.released) = (false, true);
            self.act();
            self.act();
        }

        fn drag(&mut self, from: Point, to: Point) {
            self.hover(from);
            (self.input.down, self.input.pressed) = (true, true);
            self.act();
            self.hover(Point::new((from.x + to.x) * 0.5, (from.y + to.y) * 0.5));
            self.hover(to);
            assert!(self.shell.arrange.drag.is_some_and(|d| d.moving));
            (self.input.down, self.input.released) = (false, true);
            self.act();
            self.act();
            assert!(self.shell.arrange.drag.is_none());
        }

        #[track_caller]
        fn place(&self, what: impl Fn(Item) -> bool) -> Rect {
            self.shell.arrange.places.items.iter().find(|(_, i)| what(*i)).expect("it is drawn").0
        }

        fn list(&self) -> Vec<(TabId, Option<GroupId>)> {
            self.shell.browser.workspace().tabs.iter().map(|t| (t.id, t.group)).collect()
        }
    }

    #[test]
    fn groups_are_dragged() {
        for side in ["left", "right", "top"] {
            let mut h = Harness::new(side);
            let across = side == "top";
            let near = |r: Rect, by: f32| {
                let (x, y) = if by > 0.0 { (r.x + by, r.y + by) } else { (r.right() + by, r.bottom() + by) };
                if across { Point::new(x, r.center().y) } else { Point::new(r.center().x, y) }
            };
            let g = h.shell.browser.workspace().groups[0].id;
            let t: Vec<TabId> = h.list().iter().map(|x| x.0).collect();
            let members: Vec<TabId> = h.list().iter().filter(|x| x.1 == Some(g)).map(|x| x.0).collect();
            assert_eq!(members.len(), 3);

            // A click without moving folds and unfolds the group.
            h.click(h.place(|i| i == Item::Group(g)).center());
            assert!(h.shell.browser.workspace().group(g).unwrap().collapsed, "{side}");
            h.click(h.place(|i| i == Item::Group(g)).center());
            assert!(!h.shell.browser.workspace().group(g).unwrap().collapsed, "{side}");

            // Dragging the group before the first tab moves it whole and keeps it unfolded.
            h.drag(h.place(|i| i == Item::Group(g)).center(), near(h.place(|i| matches!(i, Item::Tab(id, _) if id == t[0])), 5.0));
            assert_eq!(h.list()[..3], members.iter().map(|&id| (id, Some(g))).collect::<Vec<_>>(), "{side}");
            assert!(!h.shell.browser.workspace().group(g).unwrap().collapsed, "{side}");

            // Dragging onto pinned tabs offers no drop target and leaves the list unchanged.
            let before = h.list();
            let pin = h.place(|i| matches!(i, Item::Pin(_)));
            assert!(
                aim(
                    &h.shell.arrange.places,
                    h.shell.browser.workspace(),
                    h.shell.browser.active_workspace,
                    Dragged::Group(g),
                    pin.center()
                )
                .is_none()
            );
            h.drag(h.place(|i| i == Item::Group(g)).center(), pin.center());
            assert_eq!(h.list(), before, "{side}");

            // Make a second group of the last two ungrouped tabs and drag g onto its middle tab:
            // aim never puts g inside g2.
            let g2 = h.shell.browser.new_group(t[1]).unwrap();
            h.shell.browser.move_tab(t[2], Spot::List { before: None, group: Some(g2) });
            h.act();
            let g2_tab = h.place(|i| matches!(i, Item::Tab(id, Some(o)) if id == t[2] && o == g2));
            let aimed = aim(
                &h.shell.arrange.places,
                h.shell.browser.workspace(),
                h.shell.browser.active_workspace,
                Dragged::Group(g),
                g2_tab.center(),
            );
            assert!(matches!(aimed, Some((Target::Spot(Spot::List { group: None, .. }), _))), "{side}: {aimed:?}");
            h.drag(h.place(|i| i == Item::Group(g)).center(), g2_tab.center());
            // Both groups stay contiguous and separate.
            let g2_pos: Vec<usize> = h.list().iter().enumerate().filter(|(_, x)| x.1 == Some(g2)).map(|(i, _)| i).collect();
            let g_pos: Vec<usize> = h.list().iter().enumerate().filter(|(_, x)| x.1 == Some(g)).map(|(i, _)| i).collect();
            assert_eq!(g2_pos.len(), 2, "{side}");
            assert_eq!(g2_pos[1] - g2_pos[0], 1, "{side}");
            assert_eq!(g_pos.len(), 3, "{side}");
            assert_eq!(g_pos[2] - g_pos[0], 2, "{side}");

            // Dragging onto another workspace dot moves the whole group there, keeping metadata.
            let color = h.shell.browser.workspace().group(g).unwrap().color;
            let name = h.shell.browser.workspace().group(g).unwrap().name.clone();
            h.drag(h.place(|i| i == Item::Group(g)).center(), h.place(|i| i == Item::Dot(1)).center());
            assert!(h.shell.browser.workspace().group(g).is_none(), "{side}");
            let dst = &h.shell.browser.workspaces[1];
            let moved = dst.group(g).expect("group moved to workspace 1");
            assert_eq!((moved.name.as_str(), moved.color, moved.collapsed), (name.as_str(), color, false), "{side}");
            let moved_tabs: Vec<TabId> = dst.tabs.iter().filter(|tab| tab.group == Some(g)).map(|tab| tab.id).collect();
            assert_eq!(moved_tabs, members, "{side}");
        }
    }
}
