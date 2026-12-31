//! What has a place of its own on the page: themes, buttons, shortcuts, sites, filter lists
//! and files.

use std::path::PathBuf;

use oxide_core::updates::State;
use oxide_gfx::{Quad, Rect};

use crate::commands::Command;
use crate::icons::Icon;
use crate::layout;
use crate::settings::defs::{SITE, for_all, site_kind};
use crate::settings::look::{self, Look};
use crate::settings::{Def, Kind, Settings, find, keys, number, site_named};
use crate::shell::Action;
use crate::text_field::{Options, text_field};
use crate::tokens::{Palette, ThemeMode};
use crate::ui::{Align, CursorKind, Id, id};
use crate::widgets;

use super::{Ask, Page, SettingsAction, Standing, What};

/// Where Oxide tells of itself.
pub(super) const WEBSITE: &str = "https://oxide.techtini.dev";

impl Page<'_, '_> {
    /// Buttons side by side. Returns the one that was clicked.
    fn button_row(&mut self, key: &str, labels: &[(&str, bool)]) -> Option<usize> {
        let tk = self.ui.theme.tokens;
        let widths: Vec<f32> = labels.iter().map(|l| widgets::button_width(self.ui, l.0)).collect();
        // Over several lines if there is no room.
        let mut places = Vec::new();
        let (mut x, mut row, room) = (0.0, 0.0, self.room());
        for w in widths {
            if x > 0.0 && x + w > room {
                (x, row) = (0.0, row + 1.0);
            }
            places.push(Rect::new(x, row * (tk.space.s8 + tk.space.s2), w.min(room), tk.space.s8));
            x += w + tk.space.s2;
        }
        let area = self.under((row + 1.0) * (tk.space.s8 + tk.space.s2) - tk.space.s2);
        let mut picked = None;
        for (i, ((label, enabled), r)) in labels.iter().zip(places).enumerate() {
            if widgets::button(self.ui, id(("settings.button", key, i)), r.translate(area.x, area.y), label, false, *enabled) {
                picked = Some(i);
            }
        }
        picked
    }

    // ---- what this is -------------------------------------------------------------------------

    pub(super) fn info(&mut self) {
        let tk = self.ui.theme.tokens;
        self.heading("Oxide");
        self.row("Version", oxide_core::updates::VERSION, (0.0, 0.0), None);

        let (head, more, buttons) = crate::updates::report(self.versions.as_ref(), self.asked);
        // A build that doesn't look can't be told to.
        let can = !matches!(self.versions, None | Some((State::Off(_), _)));
        let label = "Check for updates";
        let w = widgets::button_width(self.ui, label);
        let r = self.row(&head, &more, (w, tk.space.s8), None);
        self.st.told = r.y >= self.frame.y && r.bottom() <= self.frame.bottom();
        if widgets::button(self.ui, id("settings.updates.check"), r, label, false, can) {
            self.actions.push(Action::Run(Command::CheckForUpdates));
        }
        if !buttons.is_empty() {
            let labels: Vec<(&str, bool)> = buttons.iter().map(|b| (b.0, true)).collect();
            if let Some(i) = self.button_row("updates", &labels) {
                self.actions.push(Action::Update(buttons[i].1));
            }
        }

        let style = tk.type_.body;
        let w = self.ui.measure(&style, WEBSITE).width.ceil();
        let r = self.row("Website", "", (w, tk.space.s8), None);
        if self.link(id("settings.website"), r, WEBSITE) {
            self.actions.push(Action::Go { url: WEBSITE.into(), new_tab: true });
        }
    }

    /// An address to go to, as text. Returns whether it was chosen.
    fn link(&mut self, id: Id, r: Rect, text: &str) -> bool {
        let tk = self.ui.theme.tokens;
        let p = *self.ui.theme.p();
        let resp = self.ui.interact(id, r, true);
        if resp.hovered {
            self.ui.cursor = CursorKind::Pointer;
        }
        self.ui.label(&tk.type_.body, text, r, p.accent, Align::Start, Some(self.bg));
        let line = r.center().y + tk.type_.body.line_height * 0.5 - tk.size.hairline;
        self.ui.hairline_h(r.x, line.round(), r.w, p.accent.fade(0.4 + 0.6 * resp.hover_t));
        if resp.focused {
            self.ui.focus_ring(r, tk.radius.sm);
        }
        resp.clicked
    }

    // ---- themes -------------------------------------------------------------------------------

    fn preview(&mut self, look: &Look, mode: ThemeMode) -> Palette {
        if let Some((.., p)) = self.st.previews.iter().find(|(l, m, _)| l == look && *m == mode) {
            return *p;
        }
        let mut s = Settings::default();
        look::wear(&mut s, look);
        let p = look::theme(&s, mode, false).tokens.palette;
        if self.st.previews.len() > 2 * look::MAX_THEMES {
            self.st.previews.clear();
        }
        self.st.previews.push((look.clone(), mode, p));
        p
    }

    pub(super) fn themes(&mut self, d: &'static Def) {
        let tk = self.ui.theme.tokens;
        let p = *self.ui.theme.p();
        let mode = self.ui.theme.mode;
        self.row("Themes", "A theme is the colours, fonts, sizes, corners and motion below.", (0.0, 0.0), None);
        let mine = look::saved(self.s);
        let all: Vec<(Look, bool)> =
            look::presets().iter().map(|l| (l.clone(), false)).chain(mine.into_iter().map(|l| (l, true))).collect();
        let (gap, room) = (tk.space.s2, self.room());
        let columns = ((room + gap) / (136.0 + gap)).floor().max(1.0);
        let (tw, th) = (((room + gap) / columns - gap).floor(), 88.0);
        let rows = (all.len() as f32 / columns).ceil();
        let area = self.under(rows * (th + gap) - gap);
        for (i, (look, own)) in all.iter().enumerate() {
            let (col, row) = ((i as f32) % columns, (i as f32 / columns).floor());
            let r = Rect::new(area.x + col * (tw + gap), area.y + row * (th + gap), tw, th);
            let on = look::is_worn(self.s, look);
            let resp = self.ui.interact(id(("settings.theme", i)), r, true);
            let c = self.preview(look, mode);
            self.ui.panel(r, c.bg_sidebar, tk.radius.md, if on { p.accent } else { p.border_strong.mix(p.text_secondary, resp.hover_t) });
            if on {
                self.ui.quad(Quad::rect(r, oxide_gfx::Color::TRANSPARENT).radius(tk.radius.md).border(tk.size.focus_ring, p.accent));
            }
            // A small window: tabs, and a page with a button.
            let inner = Rect::new(r.x + tk.space.s2, r.y + tk.space.s2, r.w - tk.space.s4, th - tk.space.s10);
            for k in 0..3 {
                let row = Rect::new(inner.x, inner.y + k as f32 * tk.space.s3, inner.w * 0.3, tk.space.s2);
                self.ui.fill(row, if k == 0 { c.bg_elevated } else { c.bg_surface }, 2.0);
            }
            let view = Rect::new(inner.x + inner.w * 0.36, inner.y, inner.w * 0.64, inner.h);
            self.ui.panel(view, c.bg_canvas, tk.space.s1.min(tk.radius.xs), c.border);
            let bar = |w: f32, y: f32| Rect::new(view.x + tk.space.s2, view.y + y, (view.w - tk.space.s4) * w, tk.space.s1);
            self.ui.fill(bar(0.7, 8.0), c.text_primary, 2.0);
            self.ui.fill(bar(0.9, 16.0), c.text_secondary, 2.0);
            self.ui.fill(Rect::new(view.x + tk.space.s2, view.bottom() - tk.space.s4, tk.space.s6, tk.space.s2), c.accent, 2.0);
            let label = Rect::new(
                r.x + tk.space.s2,
                r.bottom() - tk.space.s6 - 2.0,
                r.w - tk.space.s4 - if *own { tk.space.s6 } else { 0.0 },
                tk.space.s6,
            );
            self.ui.label(&tk.type_.meta, &look.name, label, c.text_primary, Align::Start, Some(c.bg_sidebar));
            if resp.focused {
                self.ui.focus_ring(r, tk.radius.md);
            }
            let cross = Rect::new(r.right() - tk.space.s6 - 2.0, r.bottom() - tk.space.s6 - 2.0, tk.space.s6, tk.space.s6);
            if *own && self.ui.icon_button(id(("settings.theme.forget", i)), Icon::X, cross, c.bg_sidebar, true).clicked {
                look::forget(self.s, &look.name);
            } else if resp.clicked && !on {
                self.st.before = Some(look::current(self.s, "before"));
                look::wear(self.s, look);
                self.st.mixing = None;
            }
        }
        if let Some(before) = self.st.before.clone().filter(|b| !look::is_worn(self.s, b))
            && self.button_row("theme.undo", &[("Back to how it looked before", true)]).is_some()
        {
            look::wear(self.s, &before);
            self.st.before = None;
        }

        let bw = widgets::button_width(self.ui, "Save");
        let r = self.row("Keep how it looks now", "As a theme with a name of yours.", (200.0 + bw + tk.space.s2, tk.space.s8), None);
        let name = self.st.theme_name.clone();
        let field = Rect::new(r.x, r.y, r.w - bw - tk.space.s2, r.h);
        let out = text_field(self.ui, id("settings.theme.name"), field, &name, Options { hint: "Name of the theme", ..Options::default() });
        if let Some(t) = out.changed {
            self.st.theme_name = t.chars().take(60).collect();
        }
        let has = !self.st.theme_name.trim().is_empty();
        let save = widgets::button(self.ui, id("settings.theme.save"), Rect::new(r.right() - bw, r.y, bw, r.h), "Save", false, has);
        if has && (save || out.entered) {
            let look = look::current(self.s, &self.st.theme_name);
            let said = if look::save(self.s, look) { "The theme is saved." } else { "There is no room for more themes: delete one first." };
            self.st.say(What::Theme, said);
        }
        self.files(What::Theme, "Theme as a file", "To keep it, or for another Oxide.");
        let _ = d;
    }

    // ---- files --------------------------------------------------------------------------------

    /// Export and import, through the system's window or with a path.
    fn files(&mut self, what: What, title: &str, detail: &str) {
        let tk = self.ui.theme.tokens;
        let key = format!("{what:?}");
        self.row(title, detail, (0.0, 0.0), None);
        if cfg!(windows) {
            match self.button_row(&format!("{key}.window"), &[("Export…", true), ("Import…", true)]) {
                Some(0) => self.actions.push(Action::Settings(SettingsAction::Export(what, None))),
                Some(_) => self.actions.push(Action::Settings(SettingsAction::Import(what, None))),
                None => {}
            }
        }
        let labels = ["Export there", "Import it"];
        let widths = labels.map(|l| widgets::button_width(self.ui, l));
        let buttons = widths[0] + widths[1] + 2.0 * tk.space.s2;
        let r = self.row("By its path", "", ((220.0 + buttons).min(self.room()), tk.space.s8), None);
        let field = Rect::new(r.x, r.y, (r.w - buttons).max(24.0), r.h);
        let path = &self.st.paths[what as usize].clone();
        let hint = if cfg!(windows) { "C:\\Users\\me\\oxide.json" } else { "/home/me/oxide.json" };
        let out = text_field(self.ui, id(("settings.path", &key)), field, path, Options { hint, ..Options::default() });
        if let Some(t) = out.changed {
            self.st.paths[what as usize] = t;
        }
        let path = PathBuf::from(self.st.paths[what as usize].trim().trim_matches('"'));
        let good = path.is_absolute();
        let export = Rect::new(field.right() + tk.space.s2, r.y, widths[0], r.h);
        let import = Rect::new(export.right() + tk.space.s2, r.y, widths[1], r.h);
        if widgets::button(self.ui, id(("settings.path.out", &key)), export, labels[0], false, good) {
            self.actions.push(Action::Settings(SettingsAction::Export(what, Some(path.clone()))));
        }
        if widgets::button(self.ui, id(("settings.path.in", &key)), import, labels[1], false, good) {
            self.actions.push(Action::Settings(SettingsAction::Import(what, Some(path))));
        }
        if let Some((_, note)) = self.st.note.clone().filter(|(w, _)| *w == what) {
            self.notice(&key, &note, false, &[]);
        }
    }

    pub(super) fn data(&mut self) {
        self.heading("One file with everything");
        self.files(
            What::Settings,
            "All settings",
            "With themes, shortcuts, your own rules and what you set for single sites. History, bookmarks, tabs and passwords aren't in it.",
        );
        if let Some(i) = self.st.import.clone() {
            let n = i.values.len();
            let sites: std::collections::HashSet<&str> = i.sites.iter().map(|s| s.0.as_str()).collect();
            let plural = |n: usize, one: &str, many: &str| if n == 1 { format!("1 {one}") } else { format!("{n} {many}") };
            let mut text = format!(
                "This file changes {} and has settings of their own for {}. Everything it doesn't name goes back to the default.",
                plural(n, "setting", "settings"),
                plural(sites.len(), "site", "sites")
            );
            if i.ignored > 0 {
                text +=
                    &format!(" {} will be left out: this Oxide doesn't have it, or it can't be so.", plural(i.ignored, "entry", "entries"));
            }
            if !i.warnings.is_empty() {
                text += "\n\nCareful. With this file:";
            }
            for w in &i.warnings {
                text += &format!("\n•  {w}");
            }
            match self.notice("import", &text, !i.warnings.is_empty(), &["Leave mine as they are", "Use the file"]) {
                Some(0) => self.st.import = None,
                Some(_) => {
                    let proof = self.s.bool("passwords.verify");
                    i.apply(self.s);
                    self.st.import = None;
                    let mut said = String::from("The settings are now those of the file.");
                    if proof && !self.s.bool("passwords.verify") {
                        // (Only the user can do without, once they have proved who they are.)
                        self.s.set("passwords.verify", "1");
                        said += " Oxide still asks who you are before it shows a password: a file can't change that.";
                    }
                    self.st.say(What::Settings, &said);
                }
                None => {}
            }
        }
        self.heading("Reset");
        let changed = self.s.changed().len();
        let detail = match changed {
            0 => "Everything is as Oxide comes.".to_string(),
            1 => "One setting isn't as Oxide comes.".into(),
            n => format!("{n} settings aren't as Oxide comes."),
        };
        let any = changed > 0 || self.s.sites().next().is_some();
        let w = widgets::button_width(self.ui, "Reset everything…");
        let r = self.row("All settings back to the default", &detail, (w, self.ui.theme.tokens.space.s8), None);
        if widgets::button(self.ui, id("settings.reset-all"), r, "Reset everything…", false, any) {
            self.st.reset_all = true;
        }
        if self.st.reset_all {
            let text = "Your themes, shortcuts, rules and what you set for single sites go too. This can't be undone, unless you export them first.";
            match self.notice("reset-all", text, true, &["Keep my settings", "Reset everything"]) {
                Some(0) => self.st.reset_all = false,
                Some(_) => {
                    self.s.reset_all();
                    // What is half typed somewhere doesn't come back.
                    self.st.drafts.clear();
                    self.ui.state.fields.clear();
                    self.st.reset_all = false;
                }
                None => {}
            }
        }
    }

    // ---- passwords --------------------------------------------------------------------------------

    pub(super) fn passwords(&mut self) {
        let w = widgets::button_width(self.ui, "Open");
        let detail = "Find, change, import and export them, and set a main password.";
        let r = self.row("All your passwords", detail, (w, self.ui.theme.tokens.space.s8), None);
        if widgets::button(self.ui, id("settings.passwords"), r, "Open", false, true) {
            self.actions.push(Action::Run(Command::Passwords));
        }
        self.hint(
            "Oxide's own passwords are in a file of your profile, locked with your Windows account or your main password. That keeps \
             them from other people and other computers. It doesn't keep them from a harmful program that runs under your account.",
        );
        self.hint(
            "They stay on this computer: there is no syncing yet. Google's and other managers can't be used live, but most of them \
             write a file that Oxide can import.",
        );
    }

    // ---- buttons of the window ----------------------------------------------------------------

    pub(super) fn buttons(&mut self, d: &'static Def) {
        let place = layout::PLACES.iter().find(|p| p.0 == d.key).map(|p| p.0);
        self.row(&d.title, d.detail, (0.0, 0.0), Some(&d.key));
        let names = place.map(|p| layout::at(self.s, p)).unwrap_or_default();
        self.chips(place, &names);
        // After the last place: those that are nowhere.
        if d.key == layout::PLACES.last().map_or("", |p| p.0) {
            let shown: Vec<&str> = layout::PLACES.iter().flat_map(|p| layout::at(self.s, p.0)).collect();
            let away: Vec<&'static str> = layout::button_names().iter().copied().filter(|n| !shown.contains(n)).collect();
            self.row("Not shown", "Pick one to put it somewhere.", (0.0, 0.0), None);
            self.chips(None, &away);
        }
    }

    fn chips(&mut self, place: Option<&'static str>, names: &[&'static str]) {
        let tk = self.ui.theme.tokens;
        let p = *self.ui.theme.p();
        let (h, gap, room) = (tk.space.s8, tk.space.s2, self.room());
        let mut at = Vec::new();
        let (mut x, mut y) = (0.0, 0.0);
        for n in names {
            let Some((title, icon)) = layout::describe(n) else { continue };
            let w = (self.ui.measure(&tk.type_.meta, title).width + tk.icon.size + tk.space.s6 + tk.space.s1).ceil();
            if x > 0.0 && x + w > room {
                (x, y) = (0.0, y + h + gap);
            }
            at.push((*n, title, icon, Rect::new(x, y, w, h)));
            x += w + gap;
        }
        let area = self.under(y + h);
        if at.is_empty() {
            self.ui.label(&tk.type_.meta, "None", area, p.text_tertiary, Align::Start, None);
        }
        for (name, title, icon, r) in at {
            let r = r.translate(area.x, area.y);
            let on = self.st.held == Some((place, name));
            let resp = self.ui.interact(id(("settings.chip", place, name)), r, true);
            let fill = if on { p.bg_elevated } else { self.ui.theme.interactive_fill(p.bg_surface, resp.hover_t, resp.press_t) };
            self.ui.panel(r, fill, tk.radius.md, if on { p.accent } else { p.border_strong });
            self.ui.icon(icon, Rect::new(r.x + tk.space.s2, r.y, tk.icon.size, r.h), p.text_primary, tk.icon.rest_opacity, fill);
            let tx = r.x + tk.space.s2 + tk.icon.size + tk.space.s2;
            self.ui.label(&tk.type_.meta, title, Rect::new(tx, r.y, r.right() - tx, r.h), p.text_primary, Align::Start, None);
            if resp.focused {
                self.ui.focus_ring(r, tk.radius.md);
            }
            if resp.clicked {
                self.st.held = (!on).then_some((place, name));
            }
        }
        let Some((_, name)) = self.st.held.filter(|h| h.0 == place && names.contains(&h.1)) else { return };
        let i = names.iter().position(|n| *n == name).unwrap_or(0);
        let others: Vec<_> = layout::PLACES.iter().filter(|p| Some(p.0) != place).collect();
        let titles: Vec<String> = others.iter().map(|p| format!("To: {}", p.1)).collect();
        let mut labels: Vec<(&str, bool)> = Vec::new();
        if place.is_some() {
            labels.extend([("Earlier", i > 0), ("Later", i + 1 < names.len()), ("Hide", true)]);
        }
        let first = labels.len();
        labels.extend(titles.iter().map(|t| (t.as_str(), true)));
        let picked = self.button_row(place.unwrap_or("away"), &labels);
        let to = match (picked, place) {
            (None, _) => return,
            (Some(0), Some(here)) => Some((here, i.saturating_sub(1))),
            (Some(1), Some(here)) => Some((here, i + 1)),
            (Some(2), Some(_)) => None,
            (Some(k), _) => others.get(k - first).map(|p| (p.0, usize::MAX)),
        };
        layout::put(self.s, name, place, to);
        self.st.held = Some((to.map(|t| t.0), name));
    }

    // ---- the system's choice ------------------------------------------------------------------

    pub(super) fn default_browser(&mut self) {
        if !std::mem::replace(&mut self.st.looked, true) {
            self.actions.push(Action::Settings(SettingsAction::LookDefault));
        }
        self.heading("Default browser");
        let (detail, label, can) = match self.st.standing {
            None => ("", "Choose…", false),
            Some(Standing::Chosen) => ("Links in other programs open in Oxide.", "Change…", true),
            Some(Standing::Other) => ("Links in other programs open in another browser. You choose in Windows' settings.", "Choose…", true),
            Some(Standing::Cannot(why)) => (why, "Choose…", false),
        };
        let detail = self.st.unopened.clone().unwrap_or_else(|| detail.into());
        let w = crate::widgets::button_width(self.ui, label);
        let r = self.row("Open links of other programs", &detail, (w, self.ui.theme.tokens.space.s8), None);
        if crate::widgets::button(self.ui, id("settings.default"), r, label, false, can) {
            self.actions.push(Action::Settings(SettingsAction::ChooseDefault));
        }
    }

    // ---- shortcuts ----------------------------------------------------------------------------

    pub(super) fn shortcut(&mut self, d: &'static Def) {
        let Some(c) = Command::ALL.iter().copied().find(|c| keys::setting(*c) == d.key) else { return };
        let tk = self.ui.theme.tokens;
        let p = *self.ui.theme.p();
        let (h, gap) = (tk.space.s6, tk.space.s1);
        let chords = keys::of(self.s, c);
        let badge = tk.type_.badge;
        let shown: Vec<(String, f32)> = chords
            .iter()
            .map(|k| {
                let t = k.caps().join(" ");
                let w = (self.ui.measure(&badge, &t).width + tk.space.s3 + h).ceil();
                (t, w)
            })
            .collect();
        let recording = self.st.record == Some(c);
        let add = if recording { "Press the keys… (Esc: none)" } else { "Add" };
        let add_w = (self.ui.measure(&tk.type_.meta, add).width + tk.space.s4).ceil();
        let w = shown.iter().map(|s| s.1 + gap).sum::<f32>() + add_w;
        let r = self.row(&d.title, d.detail, (w, h), Some(&d.key));
        let mut x = r.x;
        for (chord, (text, w)) in chords.iter().zip(shown) {
            let cap = Rect::new(x, r.y, w, h);
            self.ui.panel(cap, p.bg_surface, tk.radius.xs, p.border_strong);
            self.ui.label(&badge, &text, Rect::new(x + tk.space.s2, r.y, w - h, h), p.text_primary, Align::Start, None);
            let cross = Rect::new(cap.right() - h, r.y, h, h);
            let resp = self.ui.icon_button(id(("settings.key", &d.key, &text)), Icon::X, cross.inset(2.0), p.bg_surface, true);
            if resp.hovered || resp.focused {
                *self.tip = Some(("Remove this shortcut".into(), None, cross));
            }
            if resp.clicked {
                keys::take(self.s, c, chord);
            }
            x += w + gap;
        }
        let b = Rect::new(x, r.y, add_w, h);
        let resp = self.ui.interact(id(("settings.key.add", &d.key)), b, true);
        let fill = if recording { p.bg_elevated } else { self.ui.theme.interactive_fill(p.bg_surface, resp.hover_t, resp.press_t) };
        self.ui.panel(b, fill, tk.radius.xs, if recording { p.accent } else { p.border_strong });
        self.ui.label(&tk.type_.meta, add, b, p.text_primary, Align::Center, None);
        if resp.focused {
            self.ui.focus_ring(b, tk.radius.xs);
        }
        if resp.clicked {
            (self.st.record, self.st.clash) = ((!recording).then_some(c), None);
        }
        if let Some((_, chord)) = self.st.clash.clone().filter(|k| k.0 == c) {
            let others: Vec<String> = keys::clashes(self.s, c, &chord).iter().map(|o| format!("“{}”", o.title())).collect();
            let text =
                format!("{} is already the shortcut of {}. It can only be for one of them.", chord.caps().join(" "), others.join(" and "));
            match self.notice(&d.key, &text, false, &["Leave it there", "Use it here"]) {
                Some(0) => self.st.clash = None,
                Some(_) => {
                    keys::give(self.s, c, &chord, false);
                    self.st.clash = None;
                }
                None => {}
            }
        }
    }

    // ---- sites --------------------------------------------------------------------------------

    pub(super) fn sites(&mut self) {
        let tk = self.ui.theme.tokens;
        self.heading("Sites with settings of their own");
        let bw = widgets::button_width(self.ui, "Add");
        let r = self.row("Add a site", "What you set for it counts there in place of what is above.", (240.0 + bw, tk.space.s8), None);
        let now = self.st.new_site.clone();
        let field = Rect::new(r.x, r.y, r.w - bw - tk.space.s2, r.h);
        let out = text_field(self.ui, id("settings.site.new"), field, &now, Options { hint: "example.com", ..Options::default() });
        if let Some(t) = out.changed {
            self.st.new_site = t;
        }
        let site = site_named(&self.st.new_site);
        let add = widgets::button(self.ui, id("settings.site.add"), Rect::new(r.right() - bw, r.y, bw, r.h), "Add", false, site.is_some());
        if let Some(site) = site.filter(|_| add || out.entered) {
            self.st.site = Some(site);
            self.st.new_site.clear();
            self.ui.state.focus = None;
        }
        let mut all: Vec<String> = Vec::new();
        for (site, ..) in self.s.sites() {
            if all.last().is_none_or(|l| l != site) {
                all.push(site.into());
            }
        }
        if let Some(open) = self.st.site.clone().filter(|o| !all.contains(o)) {
            all.insert(0, open);
        }
        for site in all {
            self.one_site(&site);
        }
        let w = widgets::button_width(self.ui, "Clear…");
        self.heading("Browsing data");
        let r = self.row("Clear browsing data now", "History, cookies, what sites keep, and cached files.", (w, tk.space.s8), None);
        if widgets::button(self.ui, id("settings.clear"), r, "Clear…", false, true) {
            self.actions.push(Action::Run(Command::ClearBrowsingData));
        }
        let bw = widgets::button_width(self.ui, "Delete");
        let detail = match &self.st.wiped {
            Some(site) => format!("What {site} kept is gone."),
            None => "Its cookies, databases and other storage. You may be signed out of it.".into(),
        };
        let r = self.row("Delete what one site keeps", &detail, (240.0 + bw, tk.space.s8), None);
        let now = self.st.wipe.clone();
        let field = Rect::new(r.x, r.y, r.w - bw - tk.space.s2, r.h);
        let out = text_field(self.ui, id("settings.wipe.site"), field, &now, Options { hint: "example.com", ..Options::default() });
        if let Some(t) = out.changed {
            self.st.wipe = t;
            self.st.wiped = None;
        }
        let site = site_named(&self.st.wipe);
        let wipe = widgets::button(self.ui, id("settings.wipe"), Rect::new(r.right() - bw, r.y, bw, r.h), "Delete", false, site.is_some());
        // (Not with Enter: it can't be undone.)
        if let Some(site) = site.filter(|_| wipe) {
            self.actions.push(Action::Settings(SettingsAction::ClearSite(site.clone())));
            self.st.wipe.clear();
            self.st.wiped = Some(site);
            self.ui.state.focus = None;
        }
    }

    fn one_site(&mut self, site: &str) {
        let tk = self.ui.theme.tokens;
        let own: Vec<String> = SITE
            .iter()
            .filter_map(|(key, title, _)| {
                let v = self.s.of_site(site, key)?;
                let v = match site_kind(key)? {
                    Kind::Choice(of) => of.iter().find(|c| c.0 == v).map(|c| c.1.to_lowercase())?,
                    _ => format!("{v} %"),
                };
                Some(format!("{title}: {v}"))
            })
            .collect();
        let open = self.st.site.as_deref() == Some(site);
        let labels = [if open { "Done" } else { "Change" }, "Remove"];
        let widths = labels.map(|l| widgets::button_width(self.ui, l));
        let detail = if own.is_empty() { "As all others so far".to_string() } else { own.join(" · ") };
        let r = self.row(site, &detail, (widths[0] + widths[1] + tk.space.s2, tk.space.s8), None);
        if widgets::button(self.ui, id(("settings.site", site)), Rect::new(r.x, r.y, widths[0], r.h), labels[0], false, true) {
            self.st.site = (!open).then(|| site.to_string());
        }
        let remove = Rect::new(r.right() - widths[1], r.y, widths[1], r.h);
        if widgets::button(self.ui, id(("settings.site.remove", site)), remove, labels[1], false, true) {
            for (key, ..) in SITE {
                self.s.set_site(site, key, None);
            }
            self.st.site = self.st.site.take().filter(|s| s != site);
            return;
        }
        if !open {
            return;
        }
        let (x, w) = (self.x, self.w);
        (self.x, self.w) = (x + tk.space.s6, w - tk.space.s6);
        for (key, title, all) in SITE {
            let now = self.s.of_site(site, key).map(str::to_string);
            let field = format!("{site} {key}");
            match site_kind(key) {
                Some(Kind::Choice(of)) => {
                    let labels: Vec<&str> = std::iter::once("As all").chain(of.iter().map(|c| c.1)).collect();
                    let at = now.as_ref().and_then(|v| of.iter().position(|c| c.0 == v)).map_or(0, |i| i + 1);
                    if let Some(i) = self.choice(&field, title, "", &labels, at, None) {
                        self.put_site(site, key, i.checked_sub(1).map(|i| of[i].0));
                    }
                }
                Some(Kind::Number { min, max, step, unit }) => {
                    let usual = self.s.number(all);
                    let r = self.row(title, "", (264.0, tk.space.s8), None);
                    let value = now.and_then(|v| v.parse().ok()).unwrap_or(usual);
                    if let Some(v) = self.number(&field, r, value, (min, max, step), unit) {
                        self.put_site(site, key, (v != usual).then(|| number(v)).as_deref());
                    }
                }
                _ => {}
            }
            if let Some(ask) = self.st.ask.clone().filter(|a| a.site.as_deref() == Some(site) && a.key == *key) {
                match self.notice(&field, ask.why, true, &["Keep it as it is", "Change it all the same"]) {
                    Some(0) => self.st.ask = None,
                    Some(_) => {
                        self.s.set_site(site, key, Some(&ask.value));
                        self.st.ask = None;
                    }
                    None => {}
                }
            }
        }
        (self.x, self.w) = (x, w);
    }

    fn put_site(&mut self, site: &str, key: &str, value: Option<&str>) {
        let why = value.and_then(|v| (find(for_all(key))?.warn)(v)).filter(|_| Some(self.s.for_site(site, key)) != value);
        match (why, value) {
            (Some(why), Some(value)) => {
                self.st.ask = Some(Ask { site: Some(site.into()), key: key.into(), value: value.into(), why });
            }
            _ => {
                self.st.ask = None;
                self.s.set_site(site, key, value);
            }
        }
    }

    // ---- filter lists -------------------------------------------------------------------------

    pub(super) fn lists(&mut self, d: &'static Def) {
        self.row(&d.title, "Each list is kept up to date by the people who write it.", (0.0, 0.0), Some(&d.key));
        let on: Vec<&str> = self.s.get(&d.key).split_whitespace().collect();
        let mut on: Vec<String> = on.into_iter().map(str::to_string).collect();
        let before = on.clone();
        let tk = self.ui.theme.tokens;
        let row = tk.type_.body.line_height + tk.type_.meta.line_height + tk.space.s2;
        let names = oxide_net::filter::list_names();
        let area = self.under(row * names.len() as f32);
        for (i, name) in names.iter().enumerate() {
            let Some((title, about)) = oxide_net::filter::about(name) else { continue };
            let has = on.iter().any(|n| n == name);
            let state = self.lists.as_ref().and_then(|s| s.lists.iter().find(|l| l.name == *name)).filter(|_| has);
            let detail = match state {
                Some(l) if l.rules.is_some() => format!("{about} · {} rules", crate::shield::number(l.rules.unwrap_or(0))),
                Some(l) if l.problem.is_some() => format!("{about} · it couldn't be downloaded"),
                Some(_) => format!("{about} · on its way"),
                None => about.to_string(),
            };
            let mut v = has;
            let at = Rect::new(area.x, area.y + row * i as f32, area.w, row);
            widgets::checkbox(self.ui, id(("settings.list", name)), at, &mut v, title, &detail);
            match (has, v) {
                (false, true) => on.push(name.to_string()),
                (true, false) => on.retain(|n| n != name),
                _ => {}
            }
        }
        if on != before {
            self.put(&d.key, &on.join(" "));
        }
    }

    pub(super) fn lists_status(&mut self) {
        let Some(status) = self.lists.clone() else { return };
        self.heading("Updates");
        let w = widgets::button_width(self.ui, "Update now");
        let r =
            self.row(&crate::shield::lists(&status), "Lists are looked up again by themselves.", (w, self.ui.theme.tokens.space.s8), None);
        if widgets::button(self.ui, id("settings.lists.update"), r, "Update now", false, !status.updating) {
            self.actions.push(Action::Shield(crate::shield::ShieldAction::Update));
        }
        let own = status.lists.iter().filter(|l| l.name.contains("://") && l.problem.is_some());
        for l in own.cloned().collect::<Vec<_>>() {
            self.notice(&l.name, &format!("{} couldn't be used: {}", l.name, l.problem.unwrap_or_default()), true, &[]);
        }
    }
}
