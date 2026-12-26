//! The list of files the user saves: it comes up in the window's corner when a download
//! starts or a page asks for one, and goes at a click elsewhere. Opening, cancelling and
//! the rest are [`DownloadAction`]s that `app.rs` carries out.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use oxide_core::downloads::{DownloadId, Item, State};
use oxide_gfx::{Quad, Rect, TextStyle};

use crate::icons::Icon;
use crate::shell::{Action, Shell};

use crate::ui::{Align, Ui, id};
use crate::widgets;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DownloadAction {
    /// The user's answer to a page that wants to save a file.
    Allow(DownloadId),
    /// The same, and where it goes (`None`: the user is asked in a window of the system).
    AllowAs(DownloadId, Option<PathBuf>),
    Cancel(DownloadId),
    Retry(DownloadId),
    Forget(DownloadId),
    ForgetAll,
    /// Open a finished file. A program first gets a question.
    Open(DownloadId),
    /// The answer to that: run it.
    Run(DownloadId),
    Reveal(DownloadId),
    /// Close the window although files are still coming.
    Quit,
}

#[derive(Debug, Default)]
pub struct DownloadsPanel {
    pub open: bool,
    pub items: Vec<Item>,
    /// The program the user is asked about.
    pub confirm: Option<DownloadId>,
    /// Finished files that turned out to be gone.
    pub gone: HashSet<DownloadId>,
    /// The user closes the window while files are coming.
    pub quitting: bool,
    scroll: f32,
    /// Where files go by default, and where the user wants single ones.
    pub folder: Option<PathBuf>,
    places: HashMap<DownloadId, String>,
    /// That can't be.
    pub misplaced: Option<DownloadId>,
}

impl DownloadAction {
    /// The download it is about.
    pub fn id(&self) -> Option<DownloadId> {
        match self {
            Self::Allow(id) | Self::AllowAs(id, _) | Self::Cancel(id) | Self::Retry(id) | Self::Forget(id) => Some(*id),
            Self::Open(id) | Self::Run(id) | Self::Reveal(id) => Some(*id),
            Self::ForgetAll | Self::Quit => None,
        }
    }

    /// The same about another one.
    pub fn with(self, id: DownloadId) -> Self {
        match self {
            Self::Allow(_) => Self::Allow(id),
            Self::AllowAs(_, to) => Self::AllowAs(id, to),
            Self::Cancel(_) => Self::Cancel(id),
            Self::Retry(_) => Self::Retry(id),
            Self::Forget(_) => Self::Forget(id),
            Self::Open(_) => Self::Open(id),
            Self::Run(_) => Self::Run(id),
            Self::Reveal(_) => Self::Reveal(id),
            Self::ForgetAll | Self::Quit => self,
        }
    }
}

/// One list of what this window has and what others do: those on their way first, then the
/// newest.
pub fn together(own: Vec<Item>, others: &[Item]) -> Vec<Item> {
    if others.is_empty() {
        return own;
    }
    let mut all = own;
    all.extend(others.iter().cloned());
    all.sort_by_key(|i| std::cmp::Reverse((matches!(i.state, State::Asking | State::Running), i.finished)));
    all
}

impl DownloadsPanel {
    /// Takes over the list. It opens for new downloads.
    pub fn set(&mut self, items: Vec<Item>) {
        let known: HashSet<DownloadId> = self.items.iter().map(|i| i.id).collect();
        let new = |i: &Item| matches!(i.state, State::Asking | State::Running) && !known.contains(&i.id) && i.id.elsewhere().is_none();
        self.open |= items.iter().any(new);
        self.confirm = self.confirm.filter(|c| items.iter().any(|i| i.id == *c));
        self.quitting &= items.iter().any(|i| i.is_active() && i.id.elsewhere().is_none());
        self.places.retain(|id, _| items.iter().any(|i| i.id == *id && i.state == State::Asking));
        self.items = items;
    }

    /// How many are on their way to this window, which can't close without stopping them.
    pub fn active(&self) -> usize {
        self.items.iter().filter(|i| i.is_active() && i.id.elsewhere().is_none()).count()
    }

    /// How far the running ones are, together (`None`: none is running, or nobody knows).
    fn progress(&self) -> Option<f32> {
        let (mut got, mut all) = (0, 0);
        for i in self.items.iter().filter(|i| i.is_active()) {
            got += i.received;
            all += i.total?;
        }
        (all > 0).then(|| (got as f32 / all as f32).min(1.0))
    }
}

pub fn size(bytes: u64) -> String {
    let mut n = bytes as f64;
    if bytes < 1000 {
        return format!("{bytes} {}", if bytes == 1 { "byte" } else { "bytes" });
    }
    for unit in ["KB", "MB", "GB", "TB"] {
        n /= 1024.0;
        if n < 999.5 || unit == "TB" {
            return if n < 9.95 { format!("{n:.1} {unit}") } else { format!("{n:.0} {unit}") };
        }
    }
    unreachable!("the last unit takes any number")
}

/// What a line of the list says about its download.
fn status(i: &Item, gone: bool) -> String {
    let from = if i.from.is_empty() { String::new() } else { format!(" · {}", i.from) };
    match &i.state {
        State::Asking => format!("{} wants to save this", if i.from.is_empty() { "This page" } else { &i.from }),
        State::Running => {
            let mut s = match i.total {
                Some(t) => format!("{} of {}", size(i.received), size(t)),
                None => size(i.received),
            };
            if i.speed > 0.0 {
                s += &format!(" · {}/s", size(i.speed as u64));
                if let Some(t) = i.total.filter(|&t| t > i.received) {
                    s += &format!(" · {}", left((t - i.received) as f64 / i.speed));
                }
            }
            s
        }
        State::Done if gone => "It isn't there any more".into(),
        State::Done => format!("{}{from}", size(i.received)),
        State::Cancelled => format!("Cancelled{from}"),
        State::Failed(why) => match &i.part {
            Some(p) => format!("Stopped at {}: {why}", i.total.map_or(size(p.have), |t| format!("{} of {}", size(p.have), size(t)))),
            None => format!("Failed: {why}"),
        },
    }
}

fn left(seconds: f64) -> String {
    match seconds.min(1e6) as u64 {
        s @ 0..60 => format!("{} s left", s.max(1)),
        s @ 60..5400 => format!("{} min left", s.div_ceil(60)),
        s => format!("{} h left", s.div_ceil(3600)),
    }
}

/// A name that fits: its middle goes, so that its type stays in sight.
fn fitted(ui: &mut Ui, style: &TextStyle, name: &str, w: f32) -> String {
    if ui.measure(style, name).width <= w {
        return name.to_string();
    }
    let chars: Vec<char> = name.chars().collect();
    let tail = name.rfind('.').map_or(6, |i| name[i..].chars().count() + 4).min(20).min(chars.len());
    let end: String = chars[chars.len() - tail..].iter().collect();
    let (mut lo, mut hi) = (0, chars.len() - tail);
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        let s: String = chars[..mid].iter().collect::<String>() + "…" + &end;
        if ui.measure(style, &s).width <= w { lo = mid } else { hi = mid - 1 }
    }
    chars[..lo].iter().collect::<String>() + "…" + &end
}

pub fn draw(ui: &mut Ui, shell: &mut Shell, w: f32, h: f32, actions: &mut Vec<Action>) {
    let tk = ui.theme.tokens;
    let p = *ui.theme.p();
    let panel = &mut shell.downloads;
    let t = ui.animate(id("dl.panel"), if panel.open { 1.0 } else { 0.0 }, tk.motion.base);
    if t <= 0.001 {
        return;
    }
    let (pad, b) = (tk.space.s3, tk.size.icon_button);
    let (title, meta) = (tk.type_.title, tk.type_.meta);
    let row_h = title.line_height + meta.line_height + tk.space.s5;
    let head_h = b + 2.0 * tk.space.s2;
    let quit_h = if panel.quitting { meta.line_height + tk.space.s8 + tk.space.s6 } else { 0.0 };
    // A file whose place the user is asked for has a line for it.
    let place_h = tk.space.s8 + tk.space.s2;
    let wants_place = |i: &Item| i.state == State::Asking && i.choose;
    let extra = panel.items.iter().filter(|i| wants_place(i)).count() as f32 * place_h;
    let n = panel.items.len().max(1) as f32;
    let ph = (head_h + quit_h + n * row_h + extra + tk.space.s2).min((h - tk.space.s12).max(head_h + row_h)).min(520.0);
    let pw = 400.0f32.min(w - tk.space.s4);
    let r = Rect::new((w - pw - tk.space.s4).round(), (h - ph - tk.space.s4).round() + (1.0 - t) * tk.space.s2, pw, ph);
    // A click elsewhere closes it, and does what it does there.
    if ui.input.pressed && panel.open && ui.input.mouse.is_some_and(|m| !r.contains(m)) && !panel.quitting {
        panel.open = panel.items.iter().any(|i| i.state == State::Asking);
    }
    ui.quad(Quad::shadow(r.translate(0.0, 8.0), tk.radius.lg, 24.0, p.shadow.fade(t)));
    ui.quad(Quad::rect(r, p.bg_elevated.fade(t)).radius(tk.radius.lg).border(tk.size.hairline, p.border_strong.fade(t)));
    let over = ui.block(id("dl.block"), r).hovered;
    shell.over.push(r);
    if t < 0.98 {
        return;
    }
    let bg = p.bg_elevated;
    let mut act = |a: DownloadAction| actions.push(Action::Download(a));

    // Head.
    let by = r.y + tk.space.s2;
    let mut x = r.right() - pad - b;
    if ui.icon_button(id("dl.close"), Icon::X, Rect::new(x, by, b, b), bg, true).clicked {
        (panel.open, panel.quitting) = (false, false);
    }
    x -= b + tk.space.s1;
    let finished = panel.items.iter().any(|i| !matches!(i.state, State::Asking | State::Running));
    if finished && ui.icon_button(id("dl.clear"), Icon::Trash, Rect::new(x, by, b, b), bg, true).clicked {
        act(DownloadAction::ForgetAll);
    }
    ui.label(&title, "Downloads", Rect::new(r.x + pad, by, x - r.x - pad, b), p.text_primary, Align::Start, None);
    let mut y = r.y + head_h;
    if panel.quitting {
        let n = panel.active();
        let what = if n == 1 { "a download".to_string() } else { format!("{n} downloads") };
        let line = Rect::new(r.x + pad, y, r.w - 2.0 * pad, meta.line_height);
        ui.label(&meta, &format!("Closing Oxide now interrupts {what}."), line, p.text_primary, Align::Start, Some(bg));
        let ry = y + meta.line_height + tk.space.s2;
        let (quit, stay) = (widgets::button_width(ui, "Close anyway"), widgets::button_width(ui, "Keep downloading"));
        let sr = Rect::new(r.right() - pad - stay, ry, stay, tk.space.s8);
        if widgets::button(ui, id("dl.stay"), sr, "Keep downloading", true, true) {
            panel.quitting = false;
        }
        let qr = Rect::new(sr.x - tk.space.s2 - quit, ry, quit, tk.space.s8);
        if widgets::button(ui, id("dl.quit"), qr, "Close anyway", false, true) {
            act(DownloadAction::Quit);
        }
        y += quit_h;
    }
    ui.hairline_h(r.x, y, r.w, p.border);

    let list = Rect::new(r.x, y, r.w, r.bottom() - y - tk.space.s1);
    if panel.items.is_empty() {
        ui.label(&meta, "Files you save are listed here.", list, p.text_tertiary, Align::Center, None);
        return;
    }
    let max_scroll = (panel.items.len() as f32 * row_h + extra - list.h).max(0.0);
    if over || ui.input.mouse.is_some_and(|m| list.contains(m)) {
        panel.scroll += ui.input.scroll;
    }
    panel.scroll = panel.scroll.clamp(0.0, max_scroll);
    let prev = ui.push_clip(list);
    let mut next = y - panel.scroll;
    for i in &panel.items {
        let row = Rect::new(r.x, next, r.w, row_h);
        next += row_h + if wants_place(i) { place_h } else { 0.0 };
        if next < list.y || row.y > list.bottom() {
            continue;
        }
        let gone = panel.gone.contains(&i.id);
        let asked = panel.confirm == Some(i.id);
        let cy = row.center().y;
        let mut right = row.right() - pad;
        // Buttons, from the right.
        let mut text_button = |ui: &mut Ui, key: &str, label: &str, primary: bool| {
            let bw = widgets::button_width(ui, label);
            right -= bw;
            let clicked = widgets::button(ui, id((key, i.id)), Rect::new(right, cy - tk.space.s4, bw, tk.space.s8), label, primary, true);
            right -= tk.space.s2;
            clicked
        };
        if i.state == State::Asking {
            let usual = panel.folder.as_ref().map(|d| d.join(&i.name).display().to_string()).unwrap_or_default();
            let place = panel.places.get(&i.id).cloned().unwrap_or_else(|| usual.clone());
            let mut save = text_button(ui, "dl.allow", "Save", true);
            if i.choose {
                let b = if cfg!(windows) { tk.size.icon_button + tk.space.s1 } else { 0.0 };
                let line = Rect::new(r.x + pad, row.bottom() - tk.space.s1, r.w - 2.0 * pad, tk.space.s8);
                let field = Rect::new(line.x, line.y, line.w - b, line.h);
                let out = crate::text_field::text_field(ui, id(("dl.place", i.id)), field, &place, Default::default());
                if let Some(t) = out.changed {
                    panel.places.insert(i.id, t);
                    panel.misplaced = None;
                }
                save |= out.entered;
                let folder = Rect::new(line.right() - tk.size.icon_button, line.y + 2.0, tk.size.icon_button, tk.size.icon_button);
                if b > 0.0 && ui.icon_button(id(("dl.where", i.id)), Icon::Folder, folder, bg, true).clicked {
                    act(DownloadAction::AllowAs(i.id, None));
                }
            }
            if save {
                match panel.places.get(&i.id).filter(|p| **p != usual) {
                    Some(p) => act(DownloadAction::AllowAs(i.id, Some(PathBuf::from(p.trim().trim_matches('"'))))),
                    None => act(DownloadAction::Allow(i.id)),
                }
            }
            if text_button(ui, "dl.deny", "Don't", false) {
                act(DownloadAction::Cancel(i.id));
            }
        } else if asked {
            if text_button(ui, "dl.dontrun", "Cancel", true) {
                panel.confirm = None;
            }
            if text_button(ui, "dl.run", "Run", false) {
                act(DownloadAction::Run(i.id));
            }
        } else {
            let mut icon_button = |ui: &mut Ui, key: &str, icon: Icon| {
                right -= b;
                let clicked = ui.icon_button(id((key, i.id)), icon, Rect::new(right, cy - b * 0.5, b, b), bg, true).clicked;
                right -= tk.space.s1;
                clicked
            };
            match i.state {
                State::Running => {
                    if icon_button(ui, "dl.cancel", Icon::X) {
                        act(DownloadAction::Cancel(i.id));
                    }
                }
                _ => {
                    if icon_button(ui, "dl.forget", Icon::X) {
                        act(DownloadAction::Forget(i.id));
                    }
                    // (What is there of it stays in sight: it goes on from there.)
                    if i.can_retry() && icon_button(ui, "dl.retry", if i.part.is_some() { Icon::Download } else { Icon::RotateCw }) {
                        act(DownloadAction::Retry(i.id));
                    }
                    if i.state == State::Done && !gone && icon_button(ui, "dl.reveal", Icon::Folder) {
                        act(DownloadAction::Reveal(i.id));
                    }
                }
            }
        }
        // The rest of the row opens a finished file.
        let can_open = i.state == State::Done && !gone && !asked;
        let text = Rect::new(row.x + pad, row.y, right - row.x - pad, row.h);
        if can_open {
            let resp = ui.interact(id(("dl.open", i.id)), text, true);
            let hr = Rect::new(row.x + tk.space.s1, row.y + 1.0, right - row.x - tk.space.s1, row.h - 2.0);
            ui.fill(hr, p.bg_hover.fade(resp.hover_t), tk.radius.sm);
            if resp.focused {
                ui.focus_ring(hr, tk.radius.sm);
            }
            if resp.clicked {
                act(DownloadAction::Open(i.id));
            }
        }
        let name = fitted(ui, &title, &i.name, text.w);
        let ty = row.y + tk.space.s2;
        let color = if gone || matches!(i.state, State::Cancelled) { p.text_tertiary } else { p.text_primary };
        ui.label(&title, &name, Rect::new(text.x, ty, text.w, title.line_height), color, Align::Start, None);
        let line = match i.state {
            _ if asked => "Run this program? Only if you trust it.".into(),
            State::Asking if panel.misplaced == Some(i.id) => "It can't go there: that is no full path of a file".into(),
            State::Asking if i.choose && !i.from.is_empty() => format!("From {} · where should it go?", i.from),
            State::Asking if i.choose => "Where should it go?".into(),
            _ => status(i, gone),
        };
        let sr = Rect::new(text.x, ty + title.line_height + 1.0, text.w, meta.line_height);
        ui.label(&meta, &line, sr, p.text_secondary, Align::Start, Some(bg));
        if i.state == State::Running {
            let bar = Rect::new(text.x, row.bottom() - tk.space.s1 - 2.0, text.w, 2.0);
            ui.fill(bar, p.border_strong, tk.radius.full);
            if let Some(total) = i.total.filter(|&t| t > 0) {
                let part = (i.received as f32 / total as f32).min(1.0);
                ui.fill(Rect::new(bar.x, bar.y, bar.w * part, bar.h), p.accent, tk.radius.full);
            }
        }
    }
    ui.restore_clip(prev);
}

/// The button in the sidebar's foot: it shows how far the downloads are.
pub fn button(ui: &mut Ui, panel: &DownloadsPanel, key: crate::ui::Id, r: Rect, bg: oxide_gfx::Color) -> crate::ui::Response {
    let p = *ui.theme.p();
    let resp = ui.icon_button(key, Icon::Download, r, bg, true);
    if panel.active() > 0 {
        let bar = Rect::new(r.x + 4.0, r.bottom() - 3.0, r.w - 8.0, 2.0);
        ui.fill(bar, p.border_strong, 1.0);
        ui.fill(Rect::new(bar.x, bar.y, bar.w * panel.progress().unwrap_or(0.5), bar.h), p.accent, 1.0);
    } else if panel.items.iter().any(|i| i.state == State::Asking) {
        ui.fill(Rect::new(r.right() - 8.0, r.y + 4.0, 4.0, 4.0), p.accent, 2.0);
    }
    resp
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_read_well() {
        for (n, s) in [(0, "0 bytes"), (999, "999 bytes"), (1024, "1.0 KB"), (15_000, "15 KB"), (1_048_576, "1.0 MB"), (1 << 40, "1.0 TB")]
        {
            assert_eq!(size(n), s);
        }
        assert!(size(u64::MAX).ends_with("TB"));
        assert_eq!((left(0.2), left(61.0), left(f64::INFINITY)), ("1 s left".into(), "2 min left".into(), "278 h left".into()));
    }
}
