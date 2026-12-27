//! The "Clear browsing data" sheet: a time range and what to clear (history, cookies,
//! cached files). Opened from the command palette; *Clear data* emits
//! [`Action::ClearData`], which `app.rs` carries out (it owns the profile and network).

use std::time::{Duration, SystemTime};

use oxide_gfx::{Quad, Rect};

use crate::shell::{Action, Shell};
use crate::ui::{Align, Ui, id};
use crate::widgets;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimeRange {
    LastHour,
    LastDay,
    LastWeek,
    AllTime,
}

impl TimeRange {
    pub const ALL: [TimeRange; 4] = [TimeRange::LastHour, TimeRange::LastDay, TimeRange::LastWeek, TimeRange::AllTime];

    pub fn label(self) -> &'static str {
        match self {
            TimeRange::LastHour => "Last hour",
            TimeRange::LastDay => "Last 24 hours",
            TimeRange::LastWeek => "Last 7 days",
            TimeRange::AllTime => "All time",
        }
    }

    /// The start of the range (`None`: everything).
    pub fn since(self, now: SystemTime) -> Option<SystemTime> {
        let span = match self {
            TimeRange::LastHour => Duration::from_secs(3600),
            TimeRange::LastDay => Duration::from_secs(24 * 3600),
            TimeRange::LastWeek => Duration::from_secs(7 * 24 * 3600),
            TimeRange::AllTime => return None,
        };
        now.checked_sub(span)
    }
}

/// What to clear.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClearData {
    pub range: TimeRange,
    pub history: bool,
    /// And what sites keep.
    pub cookies: bool,
    pub cache: bool,
    /// Those of Oxide's own manager.
    pub passwords: bool,
}

impl Default for ClearData {
    fn default() -> Self {
        ClearData { range: TimeRange::LastHour, history: true, cookies: false, cache: true, passwords: false }
    }
}

impl ClearData {
    pub fn anything(&self) -> bool {
        self.history || self.cookies || self.cache || self.passwords
    }
}

#[derive(Debug, Default)]
pub struct ClearDataSheet {
    pub open: bool,
    pub choice: ClearData,
}

pub fn draw(ui: &mut Ui, shell: &mut Shell, w: f32, h: f32, actions: &mut Vec<Action>) {
    let tk = ui.theme.tokens;
    let p = *ui.theme.p();
    let t = ui.animate(id("clear.sheet"), if shell.clear_data.open { 1.0 } else { 0.0 }, tk.motion.base);
    if t <= 0.001 {
        return;
    }
    let full = Rect::new(0.0, 0.0, w, h);
    ui.fill(full, p.scrim.fade(t), 0.0);
    if ui.block(id("clear.scrim"), full).clicked && shell.clear_data.open {
        shell.clear_data.open = false;
    }

    let pw = 440.0f32.min(w - tk.space.s12);
    // (A private window has none of its own, and doesn't delete the others'.)
    let ph = if shell.private { 344.0 } else { 416.0 };
    let panel = Rect::new(((w - pw) * 0.5).round(), (h * 0.2).round() - (1.0 - t) * tk.space.s2, pw, ph).scale_center(0.98 + 0.02 * t);
    ui.quad(Quad::shadow(panel.translate(0.0, 16.0), tk.radius.lg, 32.0, p.shadow.fade(t)));
    ui.quad(Quad::rect(panel, p.bg_elevated.fade(t)).radius(tk.radius.lg).border(tk.size.hairline, p.border_strong.fade(t)));
    ui.block(id("clear.panel"), panel);
    if t < 0.98 {
        // Content appears once the panel has settled.
        return;
    }

    let pad = tk.space.s6;
    let (x, inner_w) = (panel.x + pad, panel.w - 2.0 * pad);
    let mut y = panel.y + pad;
    let heading = tk.type_.heading;
    ui.label(&heading, "Clear browsing data", Rect::new(x, y, inner_w, heading.line_height), p.text_primary, Align::Start, None);
    y += heading.line_height + tk.space.s4;

    let label = tk.type_.label;
    ui.label(&label, "TIME RANGE", Rect::new(x, y, inner_w, label.line_height), p.text_tertiary, Align::Start, None);
    y += label.line_height + tk.space.s2;
    let labels: Vec<&str> = TimeRange::ALL.iter().map(|r| r.label()).collect();
    let selected = TimeRange::ALL.iter().position(|r| *r == shell.clear_data.choice.range).unwrap_or(0);
    if let Some(i) = widgets::segmented(ui, id("clear.range"), Rect::new(x, y, inner_w, tk.space.s8), &labels, selected) {
        shell.clear_data.choice.range = TimeRange::ALL[i];
    }
    y += tk.space.s8 + tk.space.s5;

    let private = shell.private;
    let c = &mut shell.clear_data.choice;
    y += widgets::checkbox(
        ui,
        id("clear.history"),
        Rect::new(x, y, inner_w, 0.0),
        &mut c.history,
        "Browsing history",
        "Pages you visited and the list of downloads. The files stay.",
    );
    y += tk.space.s3;
    y += widgets::checkbox(
        ui,
        id("clear.cookies"),
        Rect::new(x, y, inner_w, 0.0),
        &mut c.cookies,
        "Cookies",
        "And what sites keep here. Signs you out of sites you signed in to in that time.",
    );
    y += tk.space.s3;
    y += widgets::checkbox(
        ui,
        id("clear.cache"),
        Rect::new(x, y, inner_w, 0.0),
        &mut c.cache,
        "Cached files",
        "Pages load from the network again.",
    );
    y += tk.space.s3;
    if !private {
        widgets::checkbox(
            ui,
            id("clear.passwords"),
            Rect::new(x, y, inner_w, 0.0),
            &mut c.passwords,
            "Passwords",
            "Those kept or changed in Oxide in that time. They can't be brought back.",
        );
    }

    // Actions, bottom right: Cancel, then the primary.
    let bh = tk.space.s8;
    let by = panel.bottom() - pad - bh;
    let clear_w = widgets::button_width(ui, "Clear data");
    let cancel_w = widgets::button_width(ui, "Cancel");
    let clear_r = Rect::new(panel.right() - pad - clear_w, by, clear_w, bh);
    let cancel_r = Rect::new(clear_r.x - tk.space.s2 - cancel_w, by, cancel_w, bh);
    if widgets::button(ui, id("clear.cancel"), cancel_r, "Cancel", false, true) {
        shell.clear_data.open = false;
    }
    let choice = shell.clear_data.choice;
    if widgets::button(ui, id("clear.go"), clear_r, "Clear data", true, choice.anything()) {
        shell.clear_data.open = false;
        // (That one is chosen anew each time.)
        shell.clear_data.choice.passwords = false;
        actions.push(Action::ClearData(choice));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranges_start_where_they_say() {
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
        assert_eq!(TimeRange::LastHour.since(now), Some(now - Duration::from_secs(3600)));
        assert_eq!(TimeRange::LastWeek.since(now), Some(now - Duration::from_secs(604_800)));
        assert_eq!(TimeRange::AllTime.since(now), None);
        assert!(ClearData::default().anything());
        assert!(!ClearData::default().passwords, "never without being asked for");
        assert!(!ClearData { history: false, cookies: false, cache: false, ..Default::default() }.anything());
    }
}
