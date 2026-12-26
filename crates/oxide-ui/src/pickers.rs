//! The pickers of a page's `<input type=color>` and of its dates and times: drawn by the
//! chrome over the page, like the list of a `<select>`.
//!
//! What a control is, its value and its limits are read from the browser's own copy of the
//! page as the picker opens; what the user picks goes back as `HostMsg::Picked`.

use oxide_core::TabId;
use oxide_core::page::{Control, DateKind, Page};
use oxide_gfx::{Point, Quad, Rect};
use oxide_html::NodeId;
use oxide_html::form::{date_format, date_value};

use crate::icons::Icon;
use crate::settings::look;
use crate::shell::{Action, Shell};
use crate::text_field::{Options, text_field};
use crate::ui::{Align, EditKey, Id, Ui, id};
use crate::widgets;

#[derive(Debug, Clone, PartialEq)]
pub struct Picker {
    pub tab: TabId,
    pub nav: u64,
    pub node: NodeId,
    /// Where the pointer was: the picker of a control that isn't to be seen opens there.
    at: Point,
    kind: Kind,
    /// It was just opened, and gets the keyboard.
    new: bool,
}

#[derive(Debug, Clone, PartialEq)]
enum Kind {
    /// Hue, saturation and lightness.
    Color([f32; 3]),
    Date(Dates),
}

/// What a date's picker shows. Days are counted from 1 January 1970.
#[derive(Debug, Clone, PartialEq)]
struct Dates {
    kind: DateKind,
    /// The day the keyboard is on; the month (or year) around it is shown.
    cursor: i64,
    chosen: Option<i64>,
    /// Minutes since midnight.
    time: i64,
    /// The first and last day there is to choose.
    limits: (i64, i64),
    /// Minutes from one time to the next.
    step: i64,
    today: i64,
    /// Whether weeks begin on a Sunday.
    sunday: bool,
    required: bool,
}

const MONTHS: [&str; 12] =
    ["January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December"];
const DAYS: [&str; 7] = ["Mo", "Tu", "We", "Th", "Fr", "Sa", "Su"];

/// The day number of a date (Howard Hinnant's `days_from_civil`).
fn day_of(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let of_year = (153 * ((m + 9) % 12) + 2) / 5 + d - 1;
    let of_era = (y - era * 400) * 365 + (y - era * 400) / 4 - (y - era * 400) / 100 + of_year;
    era * 146_097 + of_era - 719_468
}

/// The year, month and day of a day number.
fn date_of(day: i64) -> (i64, i64, i64) {
    let z = day + 719_468;
    let era = z.div_euclid(146_097);
    let of_era = z.rem_euclid(146_097);
    let year = (of_era - of_era / 1460 + of_era / 36_524 - of_era / 146_096) / 365;
    let of_year = of_era - (365 * year + year / 4 - year / 100);
    let m = (5 * of_year + 2) / 153;
    let (d, m) = (of_year - (153 * m + 2) / 5 + 1, if m < 10 { m + 3 } else { m - 9 });
    (year + era * 400 + i64::from(m <= 2), m, d)
}

/// 0: Monday.
fn weekday(day: i64) -> i64 {
    (day + 3).rem_euclid(7)
}

fn month_later(day: i64, by: i64) -> i64 {
    let (y, m, d) = date_of(day);
    let at = y * 12 + m - 1 + by;
    let (y, m) = (at.div_euclid(12), at.rem_euclid(12) + 1);
    let (next_y, next_m) = if m == 12 { (y + 1, 1) } else { (y, m + 1) };
    day_of(y, m, d.min(day_of(next_y, next_m, 1) - day_of(y, m, 1)))
}

/// The day (for a week its Monday, for a month its first) and the time a value stands for.
fn read(kind: DateKind, text: &str) -> Option<(i64, i64)> {
    let format = match kind {
        DateKind::Date => "yyyy-mm-dd",
        DateKind::Month => "yyyy-mm",
        DateKind::Week => "yyyy-Www",
        DateKind::Time => "hh:mm",
        DateKind::DateTime => "yyyy-mm-ddThh:mm",
    };
    let text = date_value(format, text);
    let time = |t: &str| Some(t.get(..2)?.parse::<i64>().ok()? * 60 + t.get(3..5)?.parse::<i64>().ok()?);
    let date = |t: &str| {
        let mut parts = t.splitn(3, '-');
        let mut number = |or: Option<&str>| parts.next().or(or)?.trim_start_matches('W').parse::<i64>().ok();
        let (y, m, d) = (number(None)?, number(None)?, number(Some("1"))?);
        (1..=9999).contains(&y).then_some((y, m, d))
    };
    match kind {
        DateKind::Time => Some((0, time(&text)?)),
        DateKind::DateTime => {
            let (d, t) = text.split_once('T')?;
            date(d).map(|(y, m, d)| day_of(y, m, d)).zip(time(t))
        }
        DateKind::Week => {
            let (y, week, _) = date(&text)?;
            // The first week has the 4th of January.
            let fourth = day_of(y, 1, 4);
            Some((fourth - weekday(fourth) + (week - 1) * 7, 0))
        }
        DateKind::Date | DateKind::Month => date(&text).map(|(y, m, d)| (day_of(y, m, d), 0)),
    }
}

fn write(kind: DateKind, day: i64, time: i64) -> String {
    let (y, m, d) = date_of(day);
    let time = format!("{:02}:{:02}", time / 60, time % 60);
    match kind {
        DateKind::Date => format!("{y:04}-{m:02}-{d:02}"),
        DateKind::Month => format!("{y:04}-{m:02}"),
        DateKind::Time => time,
        DateKind::DateTime => format!("{y:04}-{m:02}-{d:02}T{time}"),
        DateKind::Week => {
            // A week is of the year its Thursday is in.
            let thursday = day - weekday(day) + 3;
            let (y, ..) = date_of(thursday);
            format!("{y:04}-W{:02}", (thursday - day_of(y, 1, 1)) / 7 + 1)
        }
    }
}

/// Today, and the minutes since midnight, as the user's clock has them.
fn now() -> (i64, i64) {
    #[cfg(windows)]
    {
        let mut t = windows_sys::Win32::Foundation::SYSTEMTIME::default();
        // SAFETY: it only writes the struct.
        unsafe { windows_sys::Win32::System::SystemInformation::GetLocalTime(&mut t) };
        (day_of(t.wYear.into(), t.wMonth.into(), t.wDay.into()), i64::from(t.wHour) * 60 + i64::from(t.wMinute))
    }
    #[cfg(not(windows))]
    {
        let s = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
        (s / 86_400, s % 86_400 / 60)
    }
}

impl Dates {
    fn new(page: &Page, node: NodeId, kind: DateKind, value: &str, sunday: bool) -> Self {
        let (today, time) = now();
        let attr = |name| page.document.element(node).and_then(|e| e.attr(name)).unwrap_or_default();
        let (first, last) = (day_of(1, 1, 1), day_of(9999, 12, 31));
        let mut limits = (read(kind, attr("min")).map_or(first, |d| d.0), read(kind, attr("max")).map_or(last, |d| d.0));
        if kind == DateKind::Time || limits.0 > limits.1 {
            limits = (first, last);
        }
        let chosen = read(kind, value);
        let step = attr("step").parse::<f64>().ok().filter(|s| s.is_finite() && *s >= 60.0).map_or(1, |s| (s / 60.0).min(720.0) as i64);
        let cursor = chosen.map_or(today, |c| c.0).clamp(limits.0, limits.1);
        let time = chosen.map_or(time - time % step, |c| c.1);
        Self {
            kind,
            cursor,
            chosen: chosen.map(|c| c.0),
            time,
            limits,
            step,
            today,
            sunday: sunday && kind != DateKind::Week,
            required: page.document.element(node).is_some_and(|e| e.attr("required").is_some()),
        }
    }

    fn has_days(&self) -> bool {
        matches!(self.kind, DateKind::Date | DateKind::DateTime | DateKind::Week)
    }

    fn has_time(&self) -> bool {
        matches!(self.kind, DateKind::Time | DateKind::DateTime)
    }

    /// Whether there is anything to choose in the week or month from `first` to `last`.
    fn allows(&self, first: i64, last: i64) -> bool {
        last >= self.limits.0 && first <= self.limits.1
    }

    /// The first and last day of what is chosen with `day`.
    fn span(&self, day: i64) -> (i64, i64) {
        match self.kind {
            DateKind::Week => (day - weekday(day), day - weekday(day) + 6),
            DateKind::Month => {
                let (y, m, _) = date_of(day);
                (day_of(y, m, 1), month_later(day_of(y, m, 1), 1) - 1)
            }
            _ => (day, day),
        }
    }

    fn move_to(&mut self, day: i64) {
        self.cursor = day.clamp(self.limits.0, self.limits.1);
    }

    fn key(&mut self, k: &EditKey) {
        use EditKey as K;
        let c = self.cursor;
        self.move_to(match (k, self.has_days()) {
            (K::Left { .. }, true) => c - 1,
            (K::Right { .. }, true) => c + 1,
            (K::Up { .. }, true) => c - 7,
            (K::Down { .. }, true) => c + 7,
            (K::PageUp, true) => month_later(c, -1),
            (K::PageDown, true) => month_later(c, 1),
            (K::Home { .. }, true) => c - self.column(c),
            (K::End { .. }, true) => c - self.column(c) + 6,
            (K::Left { .. }, false) => month_later(c, -1),
            (K::Right { .. }, false) => month_later(c, 1),
            (K::Up { .. }, false) => month_later(c, -3),
            (K::Down { .. }, false) => month_later(c, 3),
            (K::PageUp, false) => month_later(c, -12),
            (K::PageDown, false) => month_later(c, 12),
            _ => c,
        });
    }

    fn column(&self, day: i64) -> i64 {
        if self.sunday { (weekday(day) + 1) % 7 } else { weekday(day) }
    }

    fn text(&self) -> String {
        write(self.kind, self.cursor, self.time)
    }
}

/// Whether weeks begin on a Sunday where `language` is spoken.
fn begins_on_sunday(language: &str) -> bool {
    let l = language.trim().to_ascii_lowercase();
    l.is_empty()
        || l == "en"
        || ["en-us", "en-ca", "en-in", "en-za", "pt", "es-mx", "es-co", "es-pe", "ja", "ko", "he", "hi", "th", "zh-tw"]
            .iter()
            .any(|s| l == *s || l.starts_with(&format!("{s}-")))
            && l != "pt-pt"
}

/// The picker for `node`, if it is a colour, a date or a time the user can change.
pub fn open(shell: &Shell, tab: TabId, node: NodeId, at: Point) -> Option<Picker> {
    let (nav, page) = shell.page_of(tab)?;
    let value = page.form.value(&page.document, node);
    let kind = match Control::of(&page, node)? {
        Control::Color => Kind::Color(look::to_hsl(look::parse_color(&value)?)),
        Control::Date(kind) => {
            debug_assert!(date_format(&page.document, node).is_some());
            let sunday = begins_on_sunday(shell.settings.lines("page.languages").next().unwrap_or_default());
            Kind::Date(Dates::new(&page, node, kind, &value, sunday))
        }
        _ => return None,
    };
    Some(Picker { tab, nav, node, at, kind, new: true })
}

impl Picker {
    /// The user has left it: what it has counts.
    pub fn close(&self) -> Action {
        self.pick(None, true)
    }

    fn pick(&self, value: Option<String>, done: bool) -> Action {
        Action::Pick { tab: self.tab, nav: self.nav, node: self.node, value, done }
    }
}

pub fn draw(ui: &mut Ui, shell: &mut Shell, w: f32, h: f32, actions: &mut Vec<Action>) {
    let Some(mut picker) = shell.picker.take() else { return };
    // The page went away: so does its picker.
    if !shell.on_screen(picker.tab, picker.nav) {
        actions.push(picker.close());
        return;
    }
    let anchor = crate::select_popup::anchor(shell, picker.tab, picker.node).filter(|r| r.w > 0.0 && r.h > 0.0);
    let anchor = anchor.unwrap_or(Rect::new(picker.at.x, picker.at.y, 0.0, 0.0));
    let tk = ui.theme.tokens;
    let p = *ui.theme.p();
    let pad = tk.space.s3;
    let (row, gap) = (tk.space.s8, tk.space.s2);
    let inner_w = 7.0 * row;
    let inner_h = match &picker.kind {
        Kind::Color(_) => 3.0 * tk.size.group_header + gap + row,
        Kind::Date(d) => {
            let days = if d.has_days() { row + tk.type_.meta.line_height + 6.0 * row } else { 0.0 };
            let months = if d.kind == DateKind::Month { 5.0 * row } else { 0.0 };
            let time = if d.has_time() { 2.0 * tk.size.group_header } else { 0.0 };
            days + months + time + gap + row
        }
    };
    let (pw, ph) = (inner_w + 2.0 * pad, inner_h + 2.0 * pad);
    // Below the control if it fits, else above it.
    let (below, above) = (anchor.bottom() + tk.space.s1, anchor.y - ph - tk.space.s1);
    let y = if below + ph <= h || above < 0.0 { below.min(h - ph).max(0.0) } else { above };
    let panel = Rect::new(anchor.x.min(w - pw).max(0.0).round(), y.round(), pw, ph);

    // The keyboard stays in it, and a press outside closes it.
    ui.forget_focus_order();
    if ui.block(id("pick.scrim"), Rect::new(0.0, 0.0, w, h)).press_started {
        actions.push(picker.close());
        return;
    }
    ui.quad(Quad::shadow(panel.translate(0.0, 6.0), tk.radius.md, 16.0, p.shadow));
    ui.panel(panel, p.bg_elevated, tk.radius.md, p.border_strong);
    ui.block(id("pick.panel"), panel);
    let area = panel.inset(pad);
    let new = std::mem::take(&mut picker.new);
    let done = match &mut picker.kind {
        Kind::Color(hsl) => {
            if new {
                focus(ui, id(("pick.mix", 0usize)));
            }
            color(ui, hsl, area)
        }
        Kind::Date(d) => {
            if new {
                focus(ui, if d.kind == DateKind::Time { id(("pick.time", 0usize)) } else { id("pick.grid") });
            }
            dates(ui, d, area)
        }
    };
    if let Some((value, done)) = done {
        actions.push(picker.pick(value, done));
        if done {
            return;
        }
    }
    shell.picker = Some(picker);
}

fn focus(ui: &mut Ui, id: Id) {
    (ui.state.focus, ui.state.focus_visible) = (Some(id), true);
    ui.wants_redraw = true;
}

/// The new value, and whether that was all.
type Picked = Option<(Option<String>, bool)>;

fn color(ui: &mut Ui, hsl: &mut [f32; 3], area: Rect) -> Picked {
    let tk = ui.theme.tokens;
    let p = *ui.theme.p();
    let line = tk.size.group_header;
    let mut changed = None;
    let text = |hsl: &[f32; 3]| look::color_text(look::of_hsl(*hsl)).to_ascii_lowercase();
    for (i, name) in ["Hue", "Saturation", "Lightness"].into_iter().enumerate() {
        let r = Rect::new(area.x, area.y + line * i as f32, area.w, line);
        ui.label(&tk.type_.meta, name, Rect::new(r.x, r.y, 72.0, line), p.text_secondary, Align::Start, None);
        let top = if i == 0 { 360.0 } else { 1.0 };
        let now = *hsl;
        let of = |v: f32| {
            let mut m = now;
            m[i] = v * top;
            look::of_hsl(m)
        };
        let track = Rect::new(r.x + 72.0, r.y, r.w - 72.0, line);
        if let Some(v) = widgets::color_slider(ui, id(("pick.mix", i)), track, now[i] / top, i == 0, &of) {
            // (All the way round is where it began.)
            hsl[i] = v * if i == 0 { 359.0 } else { 1.0 };
            changed = Some(text(hsl));
        }
    }
    let y = area.bottom() - tk.space.s8;
    let swatch = Rect::new(area.x, y, tk.space.s8, tk.space.s8);
    ui.panel(swatch, look::of_hsl(*hsl), tk.radius.md, p.border_strong);
    let done_w = widgets::button_width(ui, "Done");
    let field = Rect::new(swatch.right() + tk.space.s2, y, area.w - swatch.w - done_w - 2.0 * tk.space.s2, tk.space.s8);
    let out = text_field(ui, id("pick.hex"), field, &text(hsl), Options { mono: true, ..Options::default() });
    if let Some(c) = out.changed.as_deref().and_then(look::parse_color) {
        *hsl = look::to_hsl(c);
        // As it was typed, not as it comes back from here.
        changed = Some(look::color_text(c.with_alpha(1.0)).to_ascii_lowercase());
    }
    let done = widgets::button(ui, id("pick.done"), Rect::new(area.right() - done_w, y, done_w, tk.space.s8), "Done", true, true);
    let done = done || out.entered || out.cancelled;
    (done || changed.is_some()).then_some((changed, done))
}

fn dates(ui: &mut Ui, d: &mut Dates, area: Rect) -> Picked {
    let tk = ui.theme.tokens;
    let row = tk.space.s8;
    let mut chosen = false;
    if d.kind != DateKind::Time {
        chosen = calendar(ui, d, area);
    }
    let bottom = area.bottom() - row;
    if d.has_time() {
        let line = tk.size.group_header;
        let top = bottom - tk.space.s2 - 2.0 * line;
        for (i, (name, most, step)) in [("Hour", 23, 1), ("Minute", 59, d.step.min(30))].into_iter().enumerate() {
            let now = if i == 0 { d.time / 60 } else { d.time % 60 };
            let r = Rect::new(area.x, top + line * i as f32, area.w, line);
            let label = format!("{name} {now:02}");
            ui.label(&tk.type_.meta, &label, Rect::new(r.x, r.y, 72.0, line), ui.theme.p().text_primary, Align::Start, None);
            let step = if i == 1 && d.step >= 60 { 60 } else { step };
            let track = Rect::new(r.x + 72.0, r.y, r.w - 72.0, line);
            if let Some(v) = widgets::slider(ui, id(("pick.time", i)), track, now as f32 / most as f32, step as f32 / most as f32, None) {
                let v = ((v * most as f32) as f64 / step as f64).round() as i64 * step;
                let v = if v > most { v - step } else { v };
                d.time = if i == 0 { v * 60 + d.time % 60 } else { d.time / 60 * 60 + v };
            }
        }
    }
    // What needs no more is done with a click.
    if chosen {
        if !d.has_time() {
            return Some((Some(d.text()), true));
        }
        d.chosen = Some(d.cursor);
    }
    let (today, time) = now();
    let mut x = area.x;
    let mut small = |ui: &mut Ui, key: &str, label: &str, on: bool| {
        let w = widgets::button_width(ui, label) - tk.space.s2;
        let r = Rect::new(x, bottom, w, row);
        x = r.right() + tk.space.s2;
        widgets::button(ui, id(key), r, label, false, on)
    };
    if !d.required && small(ui, "pick.clear", "Clear", true) {
        return Some((Some(String::new()), true));
    }
    let name = match d.kind {
        DateKind::Date => "Today",
        DateKind::Month => "This month",
        DateKind::Week => "This week",
        _ => "Now",
    };
    let (first, last) = d.span(today);
    if small(ui, "pick.now", name, d.allows(first, last)) {
        d.move_to(today);
        d.time = time - time % d.step;
        return Some((Some(d.text()), true));
    }
    if d.has_time() {
        let w = widgets::button_width(ui, "Done") - tk.space.s2;
        if widgets::button(ui, id("pick.done"), Rect::new(area.right() - w, bottom, w, row), "Done", true, true) {
            return Some((Some(d.text()), true));
        }
    }
    None
}

/// The days of a month, or the months of a year. Whether one was chosen.
fn calendar(ui: &mut Ui, d: &mut Dates, area: Rect) -> bool {
    let tk = ui.theme.tokens;
    let p = *ui.theme.p();
    let row = tk.space.s8;
    let grid = ui.interact(id("pick.grid"), Rect::new(area.x, area.y + row, area.w, area.h - row), true);
    if grid.focused {
        ui.state.arrows = Some(id("pick.grid"));
        for k in std::mem::take(&mut ui.input.keys) {
            d.key(&k);
        }
    }
    let (year, month, _) = date_of(d.cursor);
    let days = d.has_days();
    let title = if days { format!("{} {year}", MONTHS[month as usize - 1]) } else { year.to_string() };
    let arrow = tk.size.icon_button;
    let end = Rect::new(area.x, area.y, area.w - 2.0 * arrow, row);
    ui.label(&tk.type_.title, &title, end, p.text_primary, Align::Start, None);
    for (i, icon, by) in [(0, Icon::ArrowLeft, -1), (1, Icon::ArrowRight, 1)] {
        let r = Rect::new(end.right() + arrow * i as f32, area.y + (row - arrow) * 0.5, arrow, arrow);
        let to = month_later(d.cursor, if days { by } else { by * 12 });
        if ui.icon_button(id(("pick.turn", i)), icon, r, p.bg_elevated, true).clicked {
            d.move_to(to);
        }
    }
    let (columns, cell_w, top, first) = if days {
        let names = area.y + row;
        let h = tk.type_.meta.line_height;
        for c in 0..7 {
            let name = DAYS[(c + if d.sunday { 6 } else { 0 }) % 7];
            ui.label(&tk.type_.meta, name, Rect::new(area.x + row * c as f32, names, row, h), p.text_tertiary, Align::Center, None);
        }
        let first = day_of(year, month, 1);
        (7, row, names + h, first - d.column(first))
    } else {
        (3, area.w / 3.0, area.y + row, day_of(year, 1, 1))
    };
    let mut hit = grid.clicked && ui.input.activate;
    for i in 0..if days { 42 } else { 12 } {
        let day = if days { first + i } else { month_later(first, i) };
        let r = Rect::new(area.x + cell_w * (i % columns) as f32, top + row * (i / columns) as f32, cell_w, row);
        let span = d.span(day);
        let on = d.allows(span.0, span.1);
        let resp = if on { ui.interact(id(("pick.day", i)), r, false) } else { Default::default() };
        if resp.clicked {
            d.cursor = day.clamp(d.limits.0, d.limits.1);
            hit = true;
        }
        let shape = r.inset(tk.size.hairline);
        let chosen = d.chosen.is_some_and(|c| d.span(c) == span);
        if chosen {
            ui.fill(shape, p.accent, tk.radius.sm);
        } else if resp.hover_t > 0.0 {
            ui.fill(shape, p.bg_hover.fade(resp.hover_t), tk.radius.sm);
        }
        if d.span(d.today) == span && !chosen && (days || d.kind == DateKind::Month) {
            ui.panel(shape, p.bg_elevated.with_alpha(0.0), tk.radius.sm, p.accent);
        }
        let (_, m, n) = date_of(day);
        let color = match () {
            () if chosen => p.on_accent,
            () if !on => p.text_tertiary.fade(tk.state.dimmed),
            () if days && m != month => p.text_tertiary,
            () => p.text_primary,
        };
        let label = if days { n.to_string() } else { MONTHS[m as usize - 1][..3].to_string() };
        ui.label(&tk.type_.body, &label, r, color, Align::Center, None);
        if grid.focused && (day == d.cursor || !days && m == month) {
            ui.focus_ring(shape, tk.radius.sm);
        }
    }
    hit
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn days_are_counted_both_ways() {
        assert_eq!((day_of(1970, 1, 1), day_of(2000, 3, 1), weekday(0)), (0, 11_017, 3));
        for day in (day_of(1, 1, 1)..day_of(9999, 12, 31)).step_by(977) {
            let (y, m, d) = date_of(day);
            assert_eq!(day_of(y, m, d), day);
            assert!((1..=12).contains(&m) && (1..=31).contains(&d));
        }
        assert_eq!(date_of(month_later(day_of(2024, 1, 31), 1)), (2024, 2, 29));
        assert_eq!(date_of(month_later(day_of(2024, 1, 31), -2)), (2023, 11, 30));
    }

    #[test]
    fn values_are_read_as_they_are_written() {
        for (kind, text) in [
            (DateKind::Date, "2024-02-29"),
            (DateKind::Month, "1999-12"),
            (DateKind::Week, "2020-W53"),
            (DateKind::Week, "2021-W01"),
            (DateKind::Time, "23:59"),
            (DateKind::DateTime, "0001-01-01T00:07"),
        ] {
            let (day, time) = read(kind, text).unwrap();
            assert_eq!(write(kind, day, time), text);
        }
        assert_eq!(read(DateKind::Time, "09:30:15.5"), Some((0, 570)));
        for (kind, text) in [
            (DateKind::Date, "2023-02-29"),
            (DateKind::Date, "4294967295-01-01"),
            (DateKind::Date, "é"),
            (DateKind::Week, "2021-W53"),
            (DateKind::Month, "99999999999999999999-01"),
            (DateKind::DateTime, "2020-01-01"),
            (DateKind::Time, "24:00"),
        ] {
            assert_eq!(read(kind, text), None, "{text}");
        }
    }

    #[test]
    fn weeks_begin_where_the_user_is() {
        assert!(["en-US", "pt-BR", "ja", ""].iter().all(|l| begins_on_sunday(l)));
        assert!(["de", "en-GB", "pt-PT", "fr-FR"].iter().all(|l| !begins_on_sunday(l)));
    }
}
