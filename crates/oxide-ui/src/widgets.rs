//! Small reusable controls built on [`Ui`]: buttons, checkboxes and a segmented
//! control. Every visual comes from the design tokens.

use oxide_gfx::Rect;

use crate::icons::Icon;
use crate::tokens::ThemeMode;
use crate::ui::{Align, Id, Ui};

/// A text button. `primary` uses the accent (one per surface); a disabled button
/// ignores input. Returns whether it was clicked.
pub fn button(ui: &mut Ui, id: Id, r: Rect, label: &str, primary: bool, enabled: bool) -> bool {
    let tk = ui.theme.tokens;
    let p = *ui.theme.p();
    let title = tk.type_.title;
    let resp = ui.interact(id, r, enabled);
    let (hover_t, press_t) = if enabled { (resp.hover_t, resp.press_t) } else { (0.0, 0.0) };
    let shape = r.scale_center(1.0 - (1.0 - tk.state.pressed_scale) * press_t);
    if primary {
        let lift = if ui.theme.mode == ThemeMode::Dark { 0.06 } else { -0.06 };
        let fill = if enabled { p.accent.shade(lift * hover_t) } else { p.accent.fade(0.4) };
        ui.fill(shape, fill, tk.radius.md);
        ui.label(&title, label, r, if enabled { p.on_accent } else { p.on_accent.fade(0.6) }, Align::Center, None);
    } else {
        let fill = ui.theme.interactive_fill(p.bg_surface, hover_t, press_t);
        ui.panel(shape, fill, tk.radius.md, p.border_strong);
        ui.label(&title, label, r, if enabled { p.text_primary } else { p.text_tertiary }, Align::Center, None);
    }
    if resp.focused && enabled {
        ui.focus_ring(r, tk.radius.md);
    }
    enabled && resp.clicked
}

/// The width a [`button`] needs for `label`.
pub fn button_width(ui: &mut Ui, label: &str) -> f32 {
    let tk = ui.theme.tokens;
    (ui.measure(&tk.type_.title, label).width + tk.space.s8).ceil()
}

/// A checkbox row: box, title and an optional secondary line. The whole row toggles.
/// Returns the row's height.
/// `at` gives the row's left, top and width (its height is computed).
pub fn checkbox(ui: &mut Ui, id: Id, at: Rect, value: &mut bool, title: &str, detail: &str) -> f32 {
    let (x, y, w) = (at.x, at.y, at.w);
    let tk = ui.theme.tokens;
    let p = *ui.theme.p();
    let (ts, ms) = (tk.type_.body, tk.type_.meta);
    let h = ts.line_height + if detail.is_empty() { 0.0 } else { ms.line_height } + tk.space.s2;
    let row = Rect::new(x, y, w, h);
    let resp = ui.interact(id, row, true);
    if resp.clicked {
        *value = !*value;
    }
    let size = tk.space.s4;
    let b = Rect::new(x, y + (ts.line_height - size) * 0.5, size, size);
    if *value {
        ui.fill(b, p.accent, tk.radius.xs);
        ui.icon(Icon::Check, b.inset(1.0), p.on_accent, 1.0, p.accent);
    } else {
        let fill = ui.theme.interactive_fill(p.bg_surface, resp.hover_t, resp.press_t);
        ui.panel(b, fill, tk.radius.xs, p.border_strong);
    }
    if resp.focused {
        ui.focus_ring(b, tk.radius.xs);
    }
    let tx = b.right() + tk.space.s3;
    ui.label(&ts, title, Rect::new(tx, y, w - (tx - x), ts.line_height), p.text_primary, Align::Start, None);
    if !detail.is_empty() {
        let r = Rect::new(tx, y + ts.line_height, w - (tx - x), ms.line_height);
        ui.label(&ms, detail, r, p.text_secondary, Align::Start, None);
    }
    h
}

/// A row of mutually exclusive options. Returns the index clicked, if any.
pub fn segmented(ui: &mut Ui, id: Id, r: Rect, options: &[&str], selected: usize) -> Option<usize> {
    let tk = ui.theme.tokens;
    let p = *ui.theme.p();
    let style = tk.type_.meta;
    ui.panel(r, p.bg_surface, tk.radius.md, p.border);
    let seg_w = r.w / options.len().max(1) as f32;
    let mut picked = None;
    for (i, label) in options.iter().enumerate() {
        let sr = Rect::new((r.x + seg_w * i as f32).round(), r.y, seg_w.round(), r.h).inset(2.0);
        let resp = ui.interact(crate::ui::id((id, i)), sr, true);
        if i == selected {
            ui.panel(sr, p.bg_elevated, tk.radius.sm, p.border_strong);
        } else if resp.hover_t > 0.0 {
            ui.fill(sr, p.bg_hover.fade(resp.hover_t), tk.radius.sm);
        }
        let color = if i == selected { p.text_primary } else { p.text_secondary };
        ui.label(&style, label, sr, color, Align::Center, None);
        if resp.focused {
            ui.focus_ring(sr, tk.radius.sm);
        }
        if resp.clicked {
            picked = Some(i);
        }
    }
    picked
}
