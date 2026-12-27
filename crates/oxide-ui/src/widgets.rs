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

/// Text in lines of at most `w`, broken between words.
pub fn wrap(ui: &mut Ui, style: &oxide_gfx::TextStyle, s: &str, w: f32) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    for word in s.split_whitespace() {
        if let Some(last) = lines.last_mut() {
            let longer = format!("{last} {word}");
            if ui.measure(style, &longer).width <= w {
                *last = longer;
                continue;
            }
        }
        lines.push(word.to_string());
    }
    lines
}

/// The box of a checkbox alone. Returns whether it was clicked.
pub fn tick(ui: &mut Ui, id: Id, r: Rect, on: bool) -> bool {
    let tk = ui.theme.tokens;
    let resp = ui.interact(id, r.inset(-tk.space.s1), true);
    tick_box(ui, r, on, (resp.hover_t, resp.press_t));
    if resp.focused {
        ui.focus_ring(r, tk.radius.xs);
    }
    resp.clicked
}

fn tick_box(ui: &mut Ui, b: Rect, on: bool, (hover_t, press_t): (f32, f32)) {
    let radius = ui.theme.tokens.radius.xs;
    let p = *ui.theme.p();
    if on {
        ui.fill(b, p.accent, radius);
        ui.icon(Icon::Check, b.inset(1.0), p.on_accent, 1.0, p.accent);
    } else {
        let fill = ui.theme.interactive_fill(p.bg_surface, hover_t, press_t);
        ui.panel(b, fill, radius, p.border_strong);
    }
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
    tick_box(ui, b, *value, (resp.hover_t, resp.press_t));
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

/// An on/off switch. Returns whether it was flipped.
pub fn switch(ui: &mut Ui, id: Id, r: Rect, on: bool) -> bool {
    let tk = ui.theme.tokens;
    let p = *ui.theme.p();
    let resp = ui.interact(id, r, true);
    let t = ui.animate(crate::ui::id((id, "on")), if on { 1.0 } else { 0.0 }, tk.motion.fast);
    let round = tk.radius.full.min(r.h * 0.5);
    let off = ui.theme.interactive_fill(p.bg_surface, resp.hover_t, resp.press_t);
    ui.panel(r, off.mix(p.accent, t), round, p.text_tertiary.mix(p.accent, t));
    let knob = r.h - tk.space.s2;
    let k = Rect::new(r.x + tk.space.s1 + (r.w - knob - tk.space.s2) * t, r.y + tk.space.s1, knob, knob);
    ui.fill(k, p.text_secondary.mix(p.on_accent, t), round.min(knob * 0.5));
    if resp.focused {
        ui.focus_ring(r, round);
    }
    resp.clicked
}

/// A slider at `value` of 0 to 1; arrow keys move it by `step`. `track` paints what the
/// knob moves on, or else it is the usual one. Returns where it goes.
#[allow(clippy::type_complexity)]
pub fn slider(ui: &mut Ui, id: Id, r: Rect, value: f32, step: f32, track: Option<&dyn Fn(&mut Ui, Rect)>) -> Option<f32> {
    use crate::ui::EditKey as K;
    let tk = ui.theme.tokens;
    let p = *ui.theme.p();
    let resp = ui.interact(id, r, true);
    let value = value.clamp(0.0, 1.0);
    let knob = tk.space.s4;
    let (from, room) = (r.x + knob * 0.5, (r.w - knob).max(1.0));
    let mut to = None;
    if ui.state.active == Some(id)
        && let Some(m) = ui.input.mouse
    {
        to = Some(((m.x - from) / room).clamp(0.0, 1.0));
    }
    if resp.focused {
        ui.state.arrows = Some(id);
        let mut v = value;
        for k in std::mem::take(&mut ui.input.keys) {
            match k {
                K::Left { .. } | K::Down { .. } => v -= step,
                K::Right { .. } | K::Up { .. } => v += step,
                K::PageDown => v -= step * 10.0,
                K::PageUp => v += step * 10.0,
                K::Home { .. } => v = 0.0,
                K::End { .. } => v = 1.0,
                _ => continue,
            }
            to = Some(v.clamp(0.0, 1.0));
        }
    }
    let shown = to.unwrap_or(value);
    let h = if track.is_some() { tk.space.s2 } else { tk.space.s1 };
    let line = Rect::new(r.x, r.center().y - h * 0.5, r.w, h);
    match track {
        Some(paint) => paint(ui, line),
        None => {
            ui.fill(line, p.border_strong, tk.radius.full.min(h * 0.5));
            ui.fill(Rect::new(line.x, line.y, from - r.x + room * shown, h), p.accent, tk.radius.full.min(h * 0.5));
        }
    }
    let k = Rect::new(from + room * shown - knob * 0.5, r.center().y - knob * 0.5, knob, knob);
    let round = tk.radius.full.min(knob * 0.5);
    ui.panel(k, ui.theme.interactive_fill(p.bg_elevated, resp.hover_t, resp.press_t), round, p.text_secondary);
    if resp.focused {
        ui.focus_ring(k, round);
    }
    to
}

/// A [`slider`] over colours: `of` says which one is where. `round`: they go through all hues.
pub fn color_slider(ui: &mut Ui, id: Id, r: Rect, value: f32, round: bool, of: &dyn Fn(f32) -> oxide_gfx::Color) -> Option<f32> {
    let paint = |ui: &mut Ui, line: Rect| {
        // Between a few colours the way is straight.
        let n = if round { 6 } else { 2 };
        for k in 0..n {
            let (a, b) = (k as f32 / n as f32, (k + 1) as f32 / n as f32);
            let part = Rect::new(line.x + line.w * a, line.y, line.w / n as f32, line.h);
            ui.quad(oxide_gfx::Quad::rect(part, of(a)).gradient_h(of(b)));
        }
    };
    slider(ui, id, r, value, if round { 1.0 / 72.0 } else { 0.01 }, Some(&paint))
}
