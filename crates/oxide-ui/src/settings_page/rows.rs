//! One setting: its row, and the control for what kind it is.

use oxide_gfx::{Color, Rect, TextStyle};

use crate::icons::Icon;
use crate::settings::{Def, Kind, engines, look, number};
use crate::text_field::{Options, text_field};
use crate::ui::{Align, id};
use crate::widgets;

use super::{Page, SettingsAction};

/// The least width a title keeps beside its control.
const TITLE: f32 = 176.0;

/// Sizes the window has to be laid out again for: they count once the slider is let go, or
/// it would move away from under the pointer.
const ON_RELEASE: &[&str] = &["look.text-size", "layout.side-width", "look.frame"];

impl Page<'_, '_> {
    // ---- the column ---------------------------------------------------------------------

    pub(super) fn text(&mut self, style: &TextStyle, text: &str, color: Color) {
        let m = self.ui.text_at(&style.wrapped(self.w), text, self.x, self.y, color);
        self.y += m.height.max(style.line_height);
    }

    pub(super) fn hint(&mut self, text: &str) {
        let tk = self.ui.theme.tokens;
        self.y += tk.space.s2;
        self.text(&tk.type_.body, text, self.ui.theme.p().text_secondary);
        self.y += tk.space.s2;
    }

    pub(super) fn heading(&mut self, title: &str) {
        let tk = self.ui.theme.tokens;
        self.y += tk.space.s8;
        self.mark(title);
        self.text(&tk.type_.title, title, self.ui.theme.p().text_primary);
        self.y += tk.space.s2;
        self.line();
    }

    /// Notes where `title` is drawn, if it is the one a "Go there" looks for.
    fn mark(&mut self, title: &str) {
        if self.st.seek == Some(title) && self.st.sought.is_none() {
            self.st.sought = Some((self.y, self.ui.focusables()));
        }
    }

    fn line(&mut self) {
        let c = self.ui.theme.p().border;
        self.ui.hairline_h(self.x, self.y, self.w, c);
    }

    /// The width of controls: at the right of it is the place of the reset button.
    pub(super) fn room(&self) -> f32 {
        self.w - self.ui.theme.tokens.size.icon_button - self.ui.theme.tokens.space.s2
    }

    /// A row with a title. Returns where its control of `size` goes: beside the text, or
    /// below it if there is no room. `reset`: the setting to put back to the default.
    pub(super) fn row(&mut self, title: &str, detail: &str, (cw, ch): (f32, f32), reset: Option<&str>) -> Rect {
        self.mark(title);
        let tk = self.ui.theme.tokens;
        let p = *self.ui.theme.p();
        let room = self.room();
        let beside = cw > 0.0 && cw + TITLE <= room;
        let tw = if beside { room - cw - tk.space.s4 } else { room };
        let (ts, ds) = (tk.type_.body.wrapped(tw), tk.type_.meta.wrapped(tw));
        let th = self.ui.measure(&ts, title).height.max(ts.line_height);
        let dh = if detail.is_empty() { 0.0 } else { self.ui.measure(&ds, detail).height };
        let text_h = th + dh;
        let (top, cw) = (self.y + tk.space.s3, cw.min(room));
        let (h, text_y, control) = if beside {
            let h = text_h.max(ch);
            (h, top + ((h - text_h) * 0.5).round(), Rect::new(self.x + room - cw, top + ((h - ch) * 0.5).round(), cw, ch))
        } else if cw > 0.0 {
            (text_h + tk.space.s2 + ch, top, Rect::new(self.x, top + text_h + tk.space.s2, cw, ch))
        } else {
            (text_h, top, Rect::new(self.x, top + text_h, room, 0.0))
        };
        self.ui.text_at(&ts, title, self.x, text_y, p.text_primary);
        self.ui.text_at(&ds, detail, self.x, text_y + th, p.text_secondary);
        if let Some(key) = reset.filter(|k| !self.s.is_default(k)) {
            let b = tk.size.icon_button;
            let line = if beside { h } else { text_h };
            let r = Rect::new(self.x + self.w - b, top + ((line - b) * 0.5).round(), b, b);
            let resp = self.ui.icon_button(id(("settings.reset", key)), Icon::History, r, self.bg, true);
            if resp.hovered || resp.focused {
                *self.tip = Some(("Back to the default".into(), None, r));
            }
            if resp.clicked {
                self.s.reset(key);
                (self.st.mixing, self.st.refused) = (None, None);
                self.st.drafts.remove(key);
            }
        }
        self.y = top + h + tk.space.s3;
        self.line();
        control
    }

    /// Room of height `h` that belongs to the row above it.
    pub(super) fn under(&mut self, h: f32) -> Rect {
        let tk = self.ui.theme.tokens;
        // (Over the line of the row.)
        let r = Rect::new(self.x, self.y, self.room(), h);
        let hair = Rect::new(self.x, self.y, self.w, tk.size.hairline);
        self.ui.fill(hair, self.bg, 0.0);
        self.y += h + tk.space.s3;
        self.line();
        r
    }

    /// Something to know or to answer. Returns the answer that was picked.
    pub(super) fn notice(&mut self, key: &str, text: &str, danger: bool, answers: &[&str]) -> Option<usize> {
        let tk = self.ui.theme.tokens;
        let p = *self.ui.theme.p();
        let pad = tk.space.s3;
        let style = tk.type_.body.wrapped(self.room() - 2.0 * pad);
        let h = self.ui.measure(&style, text).height;
        let row = if answers.is_empty() { 0.0 } else { tk.space.s8 + tk.space.s3 };
        let r = self.under(h + 2.0 * pad + row);
        self.ui.panel(r, p.bg_surface, tk.radius.md, if danger { p.danger } else { p.border_strong });
        self.ui.text_at(&style, text, r.x + pad, r.y + pad, p.text_primary);
        let (mut x, y) = (r.x + pad, r.bottom() - pad - tk.space.s8);
        let mut picked = None;
        for (i, a) in answers.iter().enumerate() {
            let w = widgets::button_width(self.ui, a);
            if widgets::button(self.ui, id(("settings.answer", key, i)), Rect::new(x, y, w, tk.space.s8), a, i == 0, true) {
                picked = Some(i);
            }
            x += w + tk.space.s2;
        }
        picked
    }

    // ---- settings -----------------------------------------------------------------------

    pub(super) fn put(&mut self, key: &str, value: &str) {
        self.st.put(self.s, key, value);
    }

    pub(super) fn setting(&mut self, d: &'static Def) {
        let tk = self.ui.theme.tokens;
        let ch = tk.space.s8;
        let key = d.key.as_str();
        let reset = Some(key);
        let now = self.s.get(key).to_string();
        match d.kind {
            _ if key == "search.engine" => self.engines(d),
            _ if key == "look.themes" => self.themes(d),
            _ if key == "blocker.lists" => self.lists(d),
            Kind::Items(_) => self.buttons(d),
            Kind::Keys => self.shortcut(d),
            Kind::Own(_) => {}
            Kind::Bool => {
                let r = self.row(&d.title, d.detail, (tk.space.s10, tk.space.s6), reset);
                if widgets::switch(self.ui, id(("set", key)), r, now == "1") {
                    self.put(key, if now == "1" { "0" } else { "1" });
                }
            }
            Kind::Choice(of) => {
                let labels: Vec<&str> = of.iter().map(|c| c.1).collect();
                let at = of.iter().position(|c| c.0 == now).unwrap_or(0);
                if let Some(i) = self.choice(key, &d.title, d.detail, &labels, at, reset) {
                    self.put(key, of[i].0);
                }
            }
            Kind::Number { min, max, step, unit } => {
                let r = self.row(&d.title, d.detail, (264.0, ch), reset);
                self.number(key, r, now.parse().unwrap_or(min), (min, max, step), unit);
            }
            Kind::Color { auto } => self.color(d, &now, auto),
            Kind::Font => self.font(d, &now),
            Kind::Text { hint, .. } => {
                let r = self.row(&d.title, d.detail, (280.0, ch), reset);
                self.typed(key, r, Options { hint, ..Options::default() });
            }
            Kind::Folder => {
                let label = "Choose…";
                let bw = if cfg!(windows) { widgets::button_width(self.ui, label) + tk.space.s2 } else { 0.0 };
                let r = self.row(&d.title, d.detail, (320.0 + bw, ch), reset);
                let hint = self.usual_folder();
                self.typed(key, Rect::new(r.x, r.y, r.w - bw, r.h), Options { hint: &hint, ..Options::default() });
                let b = Rect::new(r.right() - bw + tk.space.s2, r.y, bw - tk.space.s2, r.h);
                if bw > 0.0 && widgets::button(self.ui, id(("set.choose", key)), b, label, false, true) {
                    self.actions.push(crate::shell::Action::Settings(SettingsAction::PickFolder));
                }
            }
            Kind::Lines { hint, .. } => self.many_lines(d, hint),
        }
        self.after(d);
    }

    fn usual_folder(&self) -> String {
        oxide_core::downloads::default_dir().map(|d| d.display().to_string()).unwrap_or_default()
    }

    /// What there is to say about the setting just drawn.
    fn after(&mut self, d: &Def) {
        if let Some((_, text)) = self.st.refused.clone().filter(|(k, _)| *k == d.key) {
            let why = match d.kind {
                Kind::Number { min, max, unit, .. } => format!("It has to be a number from {} to {} {unit}.", number(min), number(max)),
                Kind::Folder => "It has to be the full path of a folder.".into(),
                Kind::Color { .. } => "A colour is written like #D96B43.".into(),
                _ => "This can't be used here.".into(),
            };
            let shown: String = text.chars().take(80).collect();
            self.notice(&d.key, &format!("“{shown}” wasn't taken over. {why}"), true, &[]);
        }
        if let Some(ask) = self.st.ask.clone().filter(|a| a.key == d.key && a.site.is_none()) {
            match self.notice(&d.key, ask.why, true, &["Keep it as it is", "Change it all the same"]) {
                Some(0) => self.st.ask = None,
                Some(_) => {
                    // (Whoever wants no proof has to give it first.)
                    match ask.key == "passwords.verify" {
                        true => self.st.unproven = true,
                        false => drop(self.s.set(&ask.key, &ask.value)),
                    }
                    self.st.ask = None;
                }
                None => {}
            }
        }
    }

    /// One of a few: side by side, or one below the other if they need more room.
    pub(super) fn choice(
        &mut self,
        key: &str,
        title: &str,
        detail: &str,
        labels: &[&str],
        at: usize,
        reset: Option<&str>,
    ) -> Option<usize> {
        let tk = self.ui.theme.tokens;
        let widest = labels.iter().map(|l| self.ui.measure(&tk.type_.meta, l).width).fold(0.0, f32::max);
        let w = (widest + tk.space.s6).ceil() * labels.len() as f32;
        if w <= self.room() {
            let r = self.row(title, detail, (w, tk.space.s8), reset);
            return widgets::segmented(self.ui, id(("set", key)), r, labels, at).filter(|i| *i != at);
        }
        self.row(title, detail, (0.0, 0.0), reset);
        self.radios(key, labels, at)
    }

    /// One of several, one below the other.
    pub(super) fn radios(&mut self, key: &str, labels: &[&str], at: usize) -> Option<usize> {
        let tk = self.ui.theme.tokens;
        let p = *self.ui.theme.p();
        let h = tk.size.group_header;
        let area = self.under(h * labels.len() as f32);
        let mut picked = None;
        for (i, label) in labels.iter().enumerate() {
            let r = Rect::new(area.x, area.y + h * i as f32, area.w, h);
            let resp = self.ui.interact(id(("set", key, i)), r, true);
            self.ui.fill(r, p.bg_hover.fade(resp.hover_t), tk.radius.sm);
            let dot = Rect::new(r.x + tk.space.s2, r.center().y - tk.space.s2, tk.space.s4, tk.space.s4);
            self.ui.panel(dot, p.bg_surface, tk.space.s2, if i == at { p.accent } else { p.border_strong });
            if i == at {
                self.ui.fill(dot.inset(tk.space.s1), p.accent, tk.space.s1);
            }
            let x = dot.right() + tk.space.s2;
            self.ui.label(&tk.type_.body, label, Rect::new(x, r.y, r.right() - x, h), p.text_primary, Align::Start, Some(self.bg));
            if resp.focused {
                self.ui.focus_ring(r, tk.radius.sm);
            }
            if resp.clicked && i != at {
                picked = Some(i);
            }
        }
        picked
    }

    /// A field whose text counts once the user leaves it or presses Enter.
    fn typed(&mut self, key: &str, r: Rect, o: Options<'_>) {
        let now = self.s.get(key).to_string();
        if let Some(t) = self.draft(key, r, &now, o) {
            self.put(key, &t);
        }
    }

    /// The same for any text: returns it when it is to count.
    pub(super) fn draft(&mut self, key: &str, r: Rect, now: &str, o: Options<'_>) -> Option<String> {
        let out = text_field(self.ui, id(("set.text", key)), r, now, o);
        if let Some(t) = &out.changed {
            self.st.refused = None;
            if crate::settings::find(key).is_some() {
                self.st.drafts.insert(key.into(), t.clone());
            }
        }
        if out.focused && o.lines {
            self.st.wheel.push(r);
        }
        if out.cancelled {
            self.st.drafts.remove(key);
        }
        if out.entered || out.left.is_some() {
            self.st.drafts.remove(key);
            let text = out.left.or_else(|| self.ui.state.fields.get(&id(("set.text", key))).map(|f| f.text.clone()));
            return text.filter(|t| t != now);
        }
        None
    }

    fn many_lines(&mut self, d: &'static Def, hint: &'static str) {
        let tk = self.ui.theme.tokens;
        let key = d.key.as_str();
        self.row(&d.title, d.detail, (0.0, 0.0), Some(key));
        let text = self.st.drafts.get(key).cloned().unwrap_or_else(|| self.s.get(key).to_string());
        let n = (text.lines().count() + 1).clamp(3, 10) as f32;
        let r = self.under(n * tk.type_.body.line_height + tk.space.s4);
        self.typed(key, r, Options { hint, mono: true, lines: true, ..Options::default() });
        if let Some(bad) = d.kind.bad_line(&text) {
            let shown: String = bad.chars().take(80).collect();
            self.notice(key, &format!("This line can't be used and isn't kept: {shown}"), true, &[]);
        }
    }

    /// A slider with a field for the exact number.
    pub(super) fn number(&mut self, key: &str, r: Rect, now: f32, (min, max, step): (f32, f32, f32), unit: &str) -> Option<f32> {
        let tk = self.ui.theme.tokens;
        let p = *self.ui.theme.p();
        let (field_w, unit_w) = (64.0, tk.space.s8);
        let track = Rect::new(r.x, r.y, r.w - field_w - unit_w - tk.space.s3, r.h);
        let slider = id(("set", key));
        let shown = self.st.slide.as_ref().filter(|(k, _)| k == key).map_or(now, |(_, v)| *v);
        let mut new = None;
        if let Some(t) = widgets::slider(self.ui, slider, track, (shown - min) / (max - min), step / (max - min), None) {
            let v = (((min + t * (max - min)) / step).round() * step).clamp(min, max);
            if self.ui.state.active == Some(slider) && ON_RELEASE.contains(&key) {
                self.st.slide = Some((key.into(), v));
                self.ui.wants_redraw = true;
            } else if v != now {
                new = Some(v);
            }
        }
        if let Some((_, v)) = self.st.slide.clone().filter(|(k, _)| k == key)
            && (self.ui.state.active != Some(slider) || self.ui.input.released)
        {
            self.st.slide = None;
            new = Some(v);
        }
        let shown = new.unwrap_or(shown);
        let field = Rect::new(track.right() + tk.space.s3, r.y, field_w, r.h);
        let typed = self.draft(key, field, &number(shown), Options::default());
        let u = Rect::new(field.right() + tk.space.s1, r.y, unit_w - tk.space.s1, r.h);
        self.ui.label(&tk.type_.meta, unit, u, p.text_secondary, Align::Start, None);
        let is_setting = crate::settings::find(key).is_some();
        if let Some(t) = typed {
            // (With the unit is fine too.)
            let t = t.trim().trim_end_matches(unit).trim().replace(',', ".");
            if is_setting {
                self.put(key, &t);
            }
            return t.parse().ok().filter(|v| (min..=max).contains(v));
        }
        if let Some(v) = new
            && is_setting
        {
            self.put(key, &number(v));
        }
        new
    }

    // ---- colours --------------------------------------------------------------------------

    fn color(&mut self, d: &'static Def, now: &str, auto: bool) {
        let tk = self.ui.theme.tokens;
        let p = *self.ui.theme.p();
        let key = d.key.as_str();
        // What it comes to if nothing is set.
        let worked_out = if key == "look.accent" { p.accent } else { p.on_accent };
        let color = look::parse_color(now).unwrap_or(worked_out);
        let r = self.row(&d.title, d.detail, (144.0, tk.space.s8), Some(key));
        let swatch = Rect::new(r.x, r.y, tk.space.s8, r.h);
        let resp = self.ui.interact(id(("set.swatch", key)), swatch, true);
        checks(self, swatch, tk.radius.md);
        self.ui.panel(swatch, color, tk.radius.md, p.border_strong.mix(p.text_secondary, resp.hover_t));
        if resp.focused {
            self.ui.focus_ring(swatch, tk.radius.md);
        }
        let open = self.st.open.as_deref() == Some(key);
        if resp.clicked {
            (self.st.open, self.st.mixing) = ((!open).then(|| key.to_string()), None);
        }
        let field = Rect::new(swatch.right() + tk.space.s2, r.y, r.right() - swatch.right() - tk.space.s2, r.h);
        self.typed(key, field, Options { hint: if auto { "Worked out" } else { "" }, mono: true, ..Options::default() });
        if open {
            self.mixer(key, color);
        }
    }

    /// Sliders for hue, saturation, lightness and opacity.
    fn mixer(&mut self, key: &str, color: Color) {
        let tk = self.ui.theme.tokens;
        let p = *self.ui.theme.p();
        let text = look::color_text(color);
        let mut mix = match self.st.mixing.take() {
            Some((k, t, m)) if k == key && t == text => m,
            _ => {
                let [h, s, l] = look::to_hsl(color);
                [h, s, l, color.a]
            }
        };
        let h = tk.size.group_header;
        let area = self.under(4.0 * h);
        let mut changed = false;
        for (i, name) in ["Hue", "Saturation", "Lightness", "Opacity"].into_iter().enumerate() {
            let r = Rect::new(area.x, area.y + h * i as f32, area.w, h);
            self.ui.label(&tk.type_.meta, name, Rect::new(r.x, r.y, 80.0, h), p.text_secondary, Align::Start, None);
            let track = Rect::new(r.x + 88.0, r.y, (r.w - 88.0).min(360.0), h);
            let top = if i == 0 { 360.0 } else { 1.0 };
            let of = |v: f32| {
                let mut m = mix;
                m[i] = v * top;
                let c = look::of_hsl([m[0], m[1], m[2]]);
                if i == 3 { c.with_alpha(m[3]) } else { c }
            };
            if let Some(v) = widgets::color_slider(self.ui, id(("set.mix", key, i)), track, mix[i] / top, i == 0, &of) {
                mix[i] = v * top;
                changed = true;
            }
        }
        let new = look::color_text(look::of_hsl([mix[0], mix[1], mix[2]]).with_alpha(mix[3]));
        if changed && new != text {
            self.put(key, &new);
            self.st.drafts.remove(key);
        }
        self.st.mixing = Some((key.into(), if changed { new } else { text }, mix));
    }

    // ---- fonts ------------------------------------------------------------------------------

    fn font(&mut self, d: &'static Def, now: &str) {
        let tk = self.ui.theme.tokens;
        let p = *self.ui.theme.p();
        let key = d.key.as_str();
        let r = self.row(&d.title, d.detail, (240.0, tk.space.s8), Some(key));
        let open = self.st.open.as_deref() == Some(key);
        let resp = self.ui.interact(id(("set.font", key)), r, true);
        let fill = self.ui.theme.interactive_fill(p.bg_surface, resp.hover_t, resp.press_t);
        self.ui.panel(r, fill, tk.radius.md, p.border_strong);
        let (text, color) = if now.is_empty() { ("Oxide's choice", p.text_secondary) } else { (now, p.text_primary) };
        self.ui.label(&tk.type_.body, text, Rect::new(r.x + tk.space.s3, r.y, r.w - tk.space.s10, r.h), color, Align::Start, Some(fill));
        let icon = Rect::new(r.right() - tk.space.s6, r.y, tk.icon.size, r.h);
        self.ui.icon(if open { Icon::ChevronUp } else { Icon::ChevronDown }, icon, p.text_secondary, 1.0, fill);
        if resp.focused {
            self.ui.focus_ring(r, tk.radius.md);
        }
        if resp.clicked {
            self.st.open = (!open).then(|| key.to_string());
            (self.st.font_page, self.st.font_query) = (0, String::new());
        }
        if open {
            self.fonts(key, now);
        }
    }

    /// The installed fonts, a page of them at a time.
    fn fonts(&mut self, key: &str, now: &str) {
        const ROWS: usize = 8;
        let tk = self.ui.theme.tokens;
        let p = *self.ui.theme.p();
        let q = self.st.font_query.to_lowercase();
        let all: Vec<String> = self.ui.text.families().into_iter().filter(|f| f.to_lowercase().contains(q.trim())).collect();
        let columns = ((self.room() / 200.0) as usize).clamp(1, 3);
        let per_page = ROWS * columns;
        let pages = all.len().div_ceil(per_page).max(1);
        self.st.font_page = self.st.font_page.min(pages - 1);
        let (h, head) = (tk.size.group_header, tk.space.s8);
        let area = self.under(head + tk.space.s2 + h * ROWS as f32);
        let b = tk.size.icon_button;
        let filter = Rect::new(area.x, area.y, (area.w - 2.0 * b - 96.0).clamp(24.0, 280.0), head);
        let query = self.st.font_query.clone();
        let out = text_field(self.ui, id(("set.fonts", key)), filter, &query, Options { hint: "Find a font", ..Options::default() });
        if let Some(t) = out.changed {
            (self.st.font_query, self.st.font_page) = (t, 0);
        }
        let next = Rect::new(area.right() - b, area.y + (head - b) * 0.5, b, b);
        let prev = next.translate(-b - 64.0, 0.0);
        let page = self.st.font_page;
        if self.ui.icon_button(id(("set.fonts.prev", key)), Icon::ArrowLeft, prev, self.bg, page > 0).clicked {
            self.st.font_page -= 1;
        }
        if self.ui.icon_button(id(("set.fonts.next", key)), Icon::ArrowRight, next, self.bg, page + 1 < pages).clicked {
            self.st.font_page += 1;
        }
        let count = Rect::new(prev.right(), area.y, next.x - prev.right(), head);
        self.ui.label(&tk.type_.meta, &format!("{} / {pages}", page + 1), count, p.text_secondary, Align::Center, None);
        if all.is_empty() {
            let r = Rect::new(area.x, area.y + head + tk.space.s2, area.w, h);
            self.ui.label(&tk.type_.body, "No font has this name.", r, p.text_secondary, Align::Start, None);
        }
        let cw = area.w / columns as f32;
        for (i, name) in all.iter().skip(page * per_page).take(per_page).enumerate() {
            let (c, row) = (i / ROWS, i % ROWS);
            let r = Rect::new(area.x + cw * c as f32, area.y + head + tk.space.s2 + h * row as f32, cw - tk.space.s2, h);
            let resp = self.ui.interact(id(("set.fonts", key, name)), r, true);
            let on = name.eq_ignore_ascii_case(now);
            let fill = if on { p.bg_elevated } else { self.bg.mix(p.bg_hover, resp.hover_t) };
            self.ui.fill(r, fill, tk.radius.sm);
            self.ui.label(&tk.type_.body, name, r.inset_xy(tk.space.s2, 0.0), p.text_primary, Align::Start, Some(fill));
            if resp.focused {
                self.ui.focus_ring(r, tk.radius.sm);
            }
            if resp.clicked {
                self.put(key, name);
            }
        }
    }

    // ---- search -------------------------------------------------------------------------------

    fn engines(&mut self, d: &'static Def) {
        let all = engines::all(self.s);
        let now = engines::chosen(self.s);
        let labels: Vec<String> =
            all.iter().map(|e| if e.keyword.is_empty() { e.name.clone() } else { format!("{}  ·  {}", e.name, e.keyword) }).collect();
        let at = all.iter().position(|e| e.name == now.name).unwrap_or(0);
        self.row(
            &d.title,
            "For what you type that is no address. Typing the short word first searches with that one instead.",
            (0.0, 0.0),
            Some(&d.key),
        );
        let labels: Vec<&str> = labels.iter().map(String::as_str).collect();
        if let Some(i) = self.radios(&d.key, &labels, at) {
            self.put(&d.key, &all[i].name);
        }
    }
}

/// What shows through a colour that isn't opaque.
fn checks(page: &mut Page<'_, '_>, r: Rect, radius: f32) {
    let half = Rect::new(r.x + r.w * 0.5, r.y, r.w * 0.5, r.h);
    page.ui.fill(r, Color::WHITE, radius);
    page.ui.fill(half, Color::hex(0x808080), radius);
}
