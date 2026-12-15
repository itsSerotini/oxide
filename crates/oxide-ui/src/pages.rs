//! What is drawn inside a viewport frame until the engine can render real pages:
//! internal `oxide://` pages (the design-system specimen, new tab, about) and a
//! placeholder for web URLs.

use oxide_core::page::{Page, PageError};
use oxide_core::{LoadState, Tab, host_of};
use oxide_gfx::{Color, Point, Quad, Rect};

use crate::icons::Icon;
use crate::motion::CubicBezier;
use crate::commands::Command;
use crate::shell::{Action, Shell};
use crate::tokens::{Palette, Theme, ThemeMode};
use crate::ui::{Align, Ui, id};

pub fn draw(ui: &mut Ui, shell: &mut Shell, tab: &Tab, frame: Rect, radius: f32, actions: &mut Vec<Action>) {
    let tk = ui.theme.tokens;
    let p = *ui.theme.p();

    // Smooth, clamped page scrolling.
    let content_h = shell.page_height.get(&tab.id).copied().unwrap_or(frame.h);
    let max_scroll = (content_h - frame.h).max(0.0);
    let target = shell.page_scroll.entry(tab.id).or_insert(0.0);
    if ui.input.mouse.is_some_and(|m| frame.contains(m)) && ui.input.scroll != 0.0 && !shell.palette.open {
        *target += ui.input.scroll;
    }
    *target = target.clamp(0.0, max_scroll);
    let target = *target;
    let scroll = ui.animate(id(("page.scroll", tab.id)), target, tk.motion.scroll).round();

    let progress = tab.load_progress();
    let height = if tab.hibernated {
        hibernated(ui, tab, frame, actions)
    } else if progress.is_some() {
        frame.h
    } else {
        match tab.url() {
            "oxide://tokens" => design_system(ui, frame, scroll),
            "oxide://newtab" => new_tab(ui, frame),
            "oxide://about" => about(ui, frame, scroll),
            _ => web(ui, tab, frame, scroll, actions),
        }
    };
    shell.page_height.insert(tab.id, height);

    // Scrollbar: appears only when content overflows.
    if height > frame.h + 1.0 {
        let track = frame.inset(tk.space.s1);
        let thumb_h = (frame.h / height * track.h).max(tk.space.s8);
        let thumb_y = track.y + (scroll / (height - frame.h)) * (track.h - thumb_h);
        let r = Rect::new(track.right() - tk.space.s1, thumb_y, tk.space.s1, thumb_h);
        ui.fill(r, p.text_tertiary.fade(0.35), tk.radius.full);
    }

    // Load progress: the accent's main job.
    if let Some(prog) = progress {
        let eased = tk.motion.curve.eval(prog);
        let w = (frame.w - 2.0 * radius) * eased;
        ui.fill(Rect::new(frame.x + radius, frame.y, w, tk.size.progress), p.accent, tk.radius.full);
        ui.wants_redraw = true;
    }
}

fn hibernated(ui: &mut Ui, tab: &Tab, frame: Rect, actions: &mut Vec<Action>) -> f32 {
    let tk = ui.theme.tokens;
    let p = *ui.theme.p();
    let resp = ui.interact(id(("wake", tab.id)), frame, false);
    let c = frame.center();
    let ir = Rect::new(c.x - 12.0, c.y - tk.space.s12, 24.0, 24.0);
    ui.icon(Icon::Moon, ir, p.text_primary, tk.icon.rest_opacity, p.bg_canvas);
    let style = tk.type_.title;
    ui.label(&style, "This tab is hibernating", Rect::new(frame.x, c.y - tk.space.s4, frame.w, tk.space.s5), p.text_primary, Align::Center, None);
    let meta = tk.type_.meta;
    ui.label(&meta, "Its renderer was discarded to save memory. Click to wake it.", Rect::new(frame.x, c.y + tk.space.s2, frame.w, tk.space.s5), p.text_secondary, Align::Center, None);
    if resp.clicked {
        actions.push(Action::Activate(tab.id));
    }
    frame.h
}

fn keycap(ui: &mut Ui, key: &str, x: f32, cy: f32) -> f32 {
    let tk = ui.theme.tokens;
    let p = *ui.theme.p();
    let style = tk.type_.badge;
    let w = ui.measure(&style, key).width + tk.space.s3;
    let r = Rect::new(x, cy - tk.space.s3, w.ceil(), tk.space.s6);
    ui.panel(r, p.bg_surface, tk.radius.xs, p.border_strong);
    ui.label(&style, key, r, p.text_secondary, Align::Center, None);
    r.w
}

fn new_tab(ui: &mut Ui, frame: Rect) -> f32 {
    let tk = ui.theme.tokens;
    let p = *ui.theme.p();
    let c = frame.center();
    let heading = tk.type_.heading;
    ui.label(&heading, "Oxide", Rect::new(frame.x, c.y - tk.space.s12, frame.w, heading.line_height), p.text_tertiary, Align::Center, None);
    // "Ctrl K  to search, open or run a command" centred as one line.
    let body = tk.type_.body;
    let rest = "to search tabs, open an address or run a command";
    let rw = ui.measure(&body, rest).width;
    let k1 = ui.measure(&tk.type_.badge, "Ctrl").width + tk.space.s3;
    let k2 = ui.measure(&tk.type_.badge, "K").width + tk.space.s3;
    let total = k1 + tk.space.s1 + k2 + tk.space.s2 + rw;
    let mut x = (c.x - total * 0.5).round();
    let cy = c.y;
    x += keycap(ui, "Ctrl", x, cy) + tk.space.s1;
    x += keycap(ui, "K", x, cy) + tk.space.s2;
    ui.label(&body, rest, Rect::new(x, cy - 10.0, rw + 1.0, 20.0), p.text_secondary, Align::Start, None);
    frame.h
}

fn placeholder(ui: &mut Ui, tab: &Tab, frame: Rect) -> f32 {
    let tk = ui.theme.tokens;
    let p = *ui.theme.p();
    let c = frame.center();
    let col_w = 440.0f32.min(frame.w - tk.space.s12);
    let x = (c.x - col_w * 0.5).round();
    let mut y = (c.y - 72.0).round();
    let url_style = tk.type_.url;
    ui.label(&url_style, tab.url(), Rect::new(x, y, col_w, 16.0), p.text_tertiary, Align::Start, Some(p.bg_canvas));
    y += tk.space.s6;
    let heading = tk.type_.heading;
    let host = host_of(tab.url()).trim_start_matches("www.");
    ui.label(&heading, host, Rect::new(x, y, col_w, heading.line_height), p.text_primary, Align::Start, Some(p.bg_canvas));
    y += heading.line_height + tk.space.s2;
    let body = tk.type_.body.wrapped(col_w);
    let m = ui.text_at(
        &body,
        "This tab hasn't been loaded yet. Press Ctrl R to load it.",
        x,
        y,
        p.text_secondary,
    );
    y += m.height + tk.space.s4;
    // Policy chip.
    let meta = tk.type_.meta;
    let label = "HTTPS-Only";
    let lw = ui.measure(&meta, label).width;
    let chip = Rect::new(x, y, (lw + tk.space.s8 + tk.space.s1).ceil(), tk.space.s6);
    ui.panel(chip, p.bg_surface, tk.radius.full, p.border);
    ui.icon(Icon::Lock, Rect::new(chip.x + tk.space.s2, chip.y, tk.icon.small, chip.h), p.text_primary, tk.icon.rest_opacity, p.bg_surface);
    ui.label(&meta, label, Rect::new(chip.x + tk.space.s6, chip.y, lw + 1.0, chip.h), p.text_secondary, Align::Start, None);
    frame.h
}

fn about(ui: &mut Ui, frame: Rect, scroll: f32) -> f32 {
    let tk = ui.theme.tokens;
    let p = *ui.theme.p();
    let col_w = 560.0f32.min(frame.w - tk.space.s12);
    let x = (frame.center().x - col_w * 0.5).round();
    let top = frame.y + tk.space.s12 - scroll;
    let mut y = top;
    let display = tk.type_.display;
    ui.label(&display, "Oxide", Rect::new(x, y, col_w, display.line_height), p.text_primary, Align::Start, None);
    y += display.line_height + tk.space.s2;
    let url = tk.type_.url;
    let version = concat!("Version ", env!("CARGO_PKG_VERSION"), " · Phase 1 shell");
    ui.label(&url, version, Rect::new(x, y, col_w, 16.0), p.text_tertiary, Align::Start, None);
    y += tk.space.s8;
    let body = tk.type_.body.wrapped(col_w);
    for para in [
        "A browser written from scratch in Rust. The chrome you are looking at is drawn by oxide-gfx: \
         SDF rounded rectangles, hairlines, capsule-stroked icons and glyphon text, composited by wgpu.",
        "Planned: oxide-net (HTTP/1.1–3, cache, cookies, content blocking), oxide-html and oxide-css \
         (spec parsers and a parallel cascade), oxide-layout (block, inline, flex, grid), oxide-js \
         (Boa behind a trait) and a multi-process, sandboxed oxide-core.",
    ] {
        let m = ui.text_at(&body, para, x, y, p.text_secondary);
        y += m.height + tk.space.s4;
    }
    y - top + tk.space.s12
}

// ---------------------------------------------------------------------------------------
// oxide://tokens — a live specimen of the design system.

fn hex(c: Color) -> String {
    let q = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
    if c.a < 1.0 {
        format!("{:.0}% {}", c.a * 100.0, if c.r > 0.5 { "white" } else { "black" })
    } else {
        format!("#{:02X}{:02X}{:02X}", q(c.r), q(c.g), q(c.b))
    }
}

fn section(ui: &mut Ui, title: &str, note: &str, x: f32, y: &mut f32, w: f32) {
    let tk = ui.theme.tokens;
    let p = *ui.theme.p();
    *y += tk.space.s10;
    let heading = tk.type_.heading;
    let hw = ui.measure(&heading, title).width;
    ui.label(&heading, title, Rect::new(x, *y, hw + 1.0, heading.line_height), p.text_primary, Align::Start, None);
    let meta = tk.type_.meta;
    ui.label(&meta, note, Rect::new(x + hw + tk.space.s3, *y + 6.0, w - hw - tk.space.s3, 16.0), p.text_tertiary, Align::Start, Some(p.bg_canvas));
    *y += heading.line_height + tk.space.s4;
}

fn swatch(ui: &mut Ui, r: Rect, fill: Color, name: &str, value: &str) {
    let tk = ui.theme.tokens;
    let p = *ui.theme.p();
    let chip = Rect::new(r.x, r.y, r.w, r.h - tk.space.s10);
    ui.panel(chip, fill, tk.radius.md, p.border);
    let title = tk.type_.title;
    ui.label(&title, name, Rect::new(r.x, chip.bottom() + tk.space.s2, r.w, 16.0), p.text_primary, Align::Start, Some(p.bg_canvas));
    let badge = tk.type_.badge;
    ui.label(&badge, value, Rect::new(r.x, chip.bottom() + tk.space.s6, r.w, 16.0), p.text_tertiary, Align::Start, Some(p.bg_canvas));
}

fn design_system(ui: &mut Ui, frame: Rect, scroll: f32) -> f32 {
    let tk = ui.theme.tokens;
    let p: Palette = *ui.theme.p();
    let col_w = 760.0f32.min(frame.w - tk.space.s12);
    let x = (frame.center().x - col_w * 0.5).round();
    let top = frame.y + tk.space.s12 - scroll;
    let mut y = top;

    let display = tk.type_.display;
    ui.label(&display, "Design System", Rect::new(x, y, col_w, display.line_height), p.text_primary, Align::Start, None);
    y += display.line_height + tk.space.s2;
    let body = tk.type_.body.wrapped(col_w);
    let mode = if ui.theme.mode == ThemeMode::Dark { "dark" } else { "light" };
    let intro = format!(
        "Every surface of Oxide's chrome is built from these tokens; this page reads them live ({mode} \
         appearance). Neutral ramp, hairlines instead of shadows, one copper accent, a 4px grid."
    );
    y += ui.text_at(&body, &intro, x, y, p.text_secondary).height;

    // Surfaces.
    section(ui, "Surfaces", "bg-canvas → bg-hover, 4–5 luminance steps", x, &mut y, col_w);
    let gap = tk.space.s3;
    let sw = ((col_w - 4.0 * gap) / 5.0).floor();
    let sh = 72.0 + tk.space.s10;
    for (i, (name, c)) in [
        ("canvas", p.bg_canvas),
        ("sidebar", p.bg_sidebar),
        ("surface", p.bg_surface),
        ("elevated", p.bg_elevated),
        ("hover", p.bg_hover),
    ]
    .into_iter()
    .enumerate()
    {
        swatch(ui, Rect::new(x + i as f32 * (sw + gap), y, sw, sh), c, name, &hex(c));
    }
    y += sh;

    // Text & lines.
    section(ui, "Content", "text ramp and 1px hairlines", x, &mut y, col_w);
    for (i, (name, c)) in [
        ("text-primary", p.text_primary),
        ("text-secondary", p.text_secondary),
        ("text-tertiary", p.text_tertiary),
        ("border", p.border),
        ("border-strong", p.border_strong),
    ]
    .into_iter()
    .enumerate()
    {
        let r = Rect::new(x + i as f32 * (sw + gap), y, sw, sh);
        let chip = Rect::new(r.x, r.y, r.w, r.h - tk.space.s10);
        if c.a < 1.0 {
            ui.panel(chip, p.bg_canvas, tk.radius.md, c);
            ui.hairline_h(chip.x + tk.space.s3, chip.center().y, chip.w - tk.space.s6, c);
        } else {
            ui.panel(chip, p.bg_canvas, tk.radius.md, p.border);
            let s = tk.type_.heading;
            ui.label(&s, "Aa", chip, c, Align::Center, None);
        }
        let title = tk.type_.title;
        ui.label(&title, name, Rect::new(r.x, chip.bottom() + tk.space.s2, r.w, 16.0), p.text_primary, Align::Start, Some(p.bg_canvas));
        let badge = tk.type_.badge;
        ui.label(&badge, &hex(c), Rect::new(r.x, chip.bottom() + tk.space.s6, r.w, 16.0), p.text_tertiary, Align::Start, Some(p.bg_canvas));
    }
    y += sh;

    // Accent.
    section(ui, "Accent", "oxidised copper — focus, primary actions, progress. Nothing else.", x, &mut y, col_w);
    swatch(ui, Rect::new(x, y, sw, sh), p.accent, "accent", &hex(p.accent));
    let ax = x + sw + tk.space.s6;
    let cy = y + 36.0;
    // Primary button.
    let title = tk.type_.title;
    let bw = ui.measure(&title, "Open in new tab").width + tk.space.s8;
    let br = Rect::new(ax, cy - 16.0, bw.ceil(), 32.0);
    let resp = ui.interact(id("ds.primary"), br, true);
    let fill = p.accent.shade(if ui.theme.mode == ThemeMode::Dark { 0.06 } else { -0.06 } * resp.hover_t);
    ui.fill(br.scale_center(1.0 - 0.02 * resp.press_t), fill, tk.radius.md);
    ui.label(&title, "Open in new tab", br, p.on_accent, Align::Center, None);
    if resp.focused {
        ui.focus_ring(br, tk.radius.md);
    }
    // Focus ring sample.
    let fx = br.right() + tk.space.s6;
    let fw = ui.measure(&title, "Focused").width + tk.space.s8;
    let fr = Rect::new(fx, cy - 16.0, fw.ceil(), 32.0);
    ui.panel(fr, p.bg_surface, tk.radius.md, p.border);
    ui.label(&title, "Focused", fr, p.text_primary, Align::Center, None);
    ui.focus_ring(fr, tk.radius.md);
    // Progress sample.
    let px = fr.right() + tk.space.s6;
    let pw = (x + col_w - px).max(0.0);
    ui.fill(Rect::new(px, cy - 1.0, pw, tk.size.progress), p.border_strong, tk.radius.full);
    ui.fill(Rect::new(px, cy - 1.0, pw * 0.62, tk.size.progress), p.accent, tk.radius.full);
    y += sh;

    // Interaction states.
    section(ui, "States", "hover +4% luminance · pressed −2% and 0.98 scale · focus 2px ring", x, &mut y, col_w);
    let theme: Theme = ui.theme;
    for (i, (name, hov, press, focus)) in [
        ("default", 0.0, 0.0, false),
        ("hover", 1.0, 0.0, false),
        ("pressed", 1.0, 1.0, false),
        ("focus-visible", 0.0, 0.0, true),
    ]
    .into_iter()
    .enumerate()
    {
        let w4 = ((col_w - 3.0 * gap) / 4.0).floor();
        let r = Rect::new(x + i as f32 * (w4 + gap), y, w4, 36.0);
        let f = theme.interactive_fill(p.bg_surface, hov, press);
        let rr = if press > 0.0 { r.scale_center(tk.state.pressed_scale) } else { r };
        ui.panel(rr, f, tk.radius.md, p.border);
        ui.label(&title, name, rr, p.text_primary, Align::Center, None);
        if focus {
            ui.focus_ring(r, tk.radius.md);
        }
    }
    y += 36.0;

    // Type scale.
    section(ui, "Type", "13 / 12 / 11 in chrome; mono for URLs and numbers", x, &mut y, col_w);
    let t = tk.type_;
    for (name, style, sample) in [
        ("display 28/36", t.display, "Content first"),
        ("heading 20/28", t.heading, "Workspaces and profiles"),
        ("input 15/20", t.input, "Search or enter address"),
        ("title 13/16 · 500", t.title, "Tab titles and primary controls"),
        ("body 13/20", t.body, "Body copy inside the chrome"),
        ("meta 12/16", t.meta, "Secondary metadata"),
        ("url 12/16 mono", t.url, "https://example.com/path?q=1"),
        ("label 11/16 · caps", t.label, "PERSONAL WORKSPACE"),
        ("badge 11/16 mono", t.badge, "7.92 ms · 120 fps"),
    ] {
        let badge = tk.type_.badge;
        let row_h = style.line_height.max(24.0) + tk.space.s2;
        ui.label(&badge, name, Rect::new(x, y, 160.0, row_h), p.text_tertiary, Align::Start, None);
        ui.label(&style, sample, Rect::new(x + 176.0, y, col_w - 176.0, row_h), p.text_primary, Align::Start, Some(p.bg_canvas));
        y += row_h;
    }

    // Spacing & radii.
    section(ui, "Grid", "every dimension is a multiple of 4px", x, &mut y, col_w);
    let sp = tk.space;
    let mut sx = x;
    for v in [sp.s1, sp.s2, sp.s3, sp.s4, sp.s6, sp.s8, sp.s10, sp.s12] {
        let r = Rect::new(sx, y + 48.0 - v, v, v);
        ui.panel(r, p.bg_elevated, 2.0, p.border_strong);
        let badge = tk.type_.badge;
        let label = format!("{v:.0}");
        ui.label(&badge, &label, Rect::new(sx, y + 52.0, v.max(16.0), 16.0), p.text_tertiary, Align::Start, None);
        sx += v.max(16.0) + tk.space.s4;
    }
    sx += tk.space.s6;
    let rd = tk.radius;
    for (name, v) in [("xs", rd.xs), ("sm", rd.sm), ("md", rd.md), ("lg", rd.lg)] {
        let r = Rect::new(sx, y, 64.0, 48.0);
        ui.panel(r, p.bg_surface, v, p.border_strong);
        let badge = tk.type_.badge;
        let label = format!("{name} {v:.0}");
        ui.label(&badge, &label, Rect::new(sx, y + 52.0, 64.0, 16.0), p.text_tertiary, Align::Start, None);
        sx += 64.0 + tk.space.s3;
    }
    y += 72.0;

    // Icons.
    section(ui, "Icons", "one stroke set · 16px box · 1.5px stroke · 0.7 → 1.0 opacity", x, &mut y, col_w);
    let cell_w = 96.0;
    let cols = ((col_w + gap) / cell_w).floor().max(1.0) as usize;
    for (i, &icon) in Icon::ALL.iter().enumerate() {
        let cx = x + (i % cols) as f32 * cell_w;
        let cy = y + (i / cols) as f32 * 64.0;
        let cell = Rect::new(cx, cy, cell_w - tk.space.s2, 56.0);
        let resp = ui.interact(id(("ds.icon", i)), cell, false);
        let bg = p.bg_canvas.mix(theme.interactive_fill(p.bg_canvas, 1.0, 0.0), resp.hover_t);
        ui.fill(cell, bg, tk.radius.md);
        let op = tk.icon.rest_opacity + (tk.icon.hover_opacity - tk.icon.rest_opacity) * resp.hover_t;
        ui.icon(icon, Rect::new(cell.x, cell.y + tk.space.s2, cell.w, 24.0), p.text_primary, op, bg);
        let badge = tk.type_.badge;
        ui.label(&badge, icon.name(), Rect::new(cell.x + tk.space.s1, cell.y + 32.0, cell.w - tk.space.s2, 16.0), p.text_tertiary, Align::Center, Some(bg));
    }
    y += (Icon::ALL.len().div_ceil(cols)) as f32 * 64.0;

    // Motion.
    section(ui, "Motion", "cubic-bezier(0.2, 0, 0, 1) · 120 / 160 / 180 ms · hover to play", x, &mut y, col_w);
    let card = Rect::new(x, y, col_w, 128.0);
    let resp = ui.interact(id("ds.motion"), card, false);
    ui.panel(card, p.bg_surface, tk.radius.md, p.border);
    let plot = Rect::new(card.x + tk.space.s4, card.y + tk.space.s4, 160.0, card.h - tk.space.s8);
    ui.hairline_h(plot.x, plot.bottom(), plot.w, p.border_strong);
    ui.hairline_v(plot.x, plot.y, plot.h, p.border_strong);
    let curve: CubicBezier = tk.motion.curve;
    let n = 40;
    let stroke = p.bg_surface.over(p.text_secondary);
    for i in 0..n {
        let a = i as f32 / n as f32;
        let b = (i + 1) as f32 / n as f32;
        let pa = Point::new(plot.x + a * plot.w, plot.bottom() - curve.eval(a) * plot.h);
        let pb = Point::new(plot.x + b * plot.w, plot.bottom() - curve.eval(b) * plot.h);
        ui.quad(Quad::segment(pa, pb, 1.5, stroke));
    }
    let track = Rect::new(plot.right() + tk.space.s8, card.center().y - 2.0, card.right() - plot.right() - tk.space.s12 - tk.space.s4, 4.0);
    ui.fill(track, p.border_strong, tk.radius.full);
    let tt = ui.animate(id("ds.motion.dot"), if resp.hovered { 1.0 } else { 0.0 }, tk.motion.slow * 2.0);
    let dot = 16.0;
    let dx = track.x + tt * (track.w - dot);
    ui.fill(Rect::new(dx, track.center().y - dot * 0.5, dot, dot), p.text_primary, tk.radius.full);
    y += card.h;

    y - top + tk.space.s12 * 2.0
}

// ---------------------------------------------------------------------------------------
// Web pages (Phase 2): the pipeline's result, until layout and paint land in Phase 3.

fn web(ui: &mut Ui, tab: &Tab, frame: Rect, scroll: f32, actions: &mut Vec<Action>) -> f32 {
    match &tab.load {
        LoadState::Loaded(page) => page_report(ui, page, frame, scroll),
        LoadState::Failed(err) => error_page(ui, tab, err, frame, actions),
        LoadState::Loading { .. } => frame.h,
        LoadState::Unloaded => placeholder(ui, tab, frame),
    }
}

/// `1234567` → `1,234,567`.
fn thousands(n: usize) -> String {
    let s = n.to_string();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

fn bytes(n: usize) -> String {
    if n >= 1024 * 1024 {
        format!("{:.1} MB", n as f32 / (1024.0 * 1024.0))
    } else if n >= 1024 {
        format!("{:.0} KB", n as f32 / 1024.0)
    } else {
        format!("{n} B")
    }
}

fn ms(d: std::time::Duration) -> String {
    let v = d.as_secs_f32() * 1000.0;
    if v < 10.0 { format!("{v:.1} ms") } else { format!("{v:.0} ms") }
}

/// A rounded chip with an optional icon; returns its width.
fn chip(ui: &mut Ui, icon: Option<Icon>, text: &str, x: f32, y: f32) -> f32 {
    let tk = ui.theme.tokens;
    let p = *ui.theme.p();
    let style = tk.type_.meta;
    let tw = ui.measure(&style, text).width;
    let icon_w = if icon.is_some() { tk.icon.small + tk.space.s1 } else { 0.0 };
    let r = Rect::new(x, y, (tw + icon_w + tk.space.s5).ceil(), tk.space.s6);
    ui.panel(r, p.bg_surface, tk.radius.full, p.border);
    let mut tx = r.x + tk.space.s2 + 2.0;
    if let Some(i) = icon {
        ui.icon(i, Rect::new(tx, r.y, tk.icon.small, r.h), p.text_primary, tk.icon.rest_opacity, p.bg_surface);
        tx += icon_w;
    }
    ui.label(&style, text, Rect::new(tx, r.y, tw + 1.0, r.h), p.text_secondary, Align::Start, None);
    r.w
}

fn page_report(ui: &mut Ui, page: &Page, frame: Rect, scroll: f32) -> f32 {
    let tk = ui.theme.tokens;
    let p = *ui.theme.p();
    let col_w = 720.0f32.min(frame.w - tk.space.s12);
    let x = (frame.center().x - col_w * 0.5).round();
    let top = frame.y + tk.space.s12 - scroll;
    let mut y = top;
    let s = &page.stats;

    let url_style = tk.type_.url;
    ui.label(&url_style, page.url.as_str(), Rect::new(x, y, col_w, 16.0), p.text_tertiary, Align::Start, Some(p.bg_canvas));
    y += tk.space.s6;
    let display = tk.type_.display;
    let title = page.title.clone().unwrap_or_else(|| host_of(page.url.as_str()).to_string());
    ui.label(&display, &title, Rect::new(x, y, col_w, display.line_height), p.text_primary, Align::Start, Some(p.bg_canvas));
    y += display.line_height + tk.space.s3;

    // Response chips.
    let mut cx = x;
    let status = format!("{} · {}", page.http_version, page.status);
    cx += chip(ui, Some(if page.url.scheme() == "https" { Icon::Lock } else { Icon::LockOpen }), &status, cx, y) + tk.space.s2;
    cx += chip(ui, None, &bytes(s.bytes), cx, y) + tk.space.s2;
    if s.from_cache {
        cx += chip(ui, Some(Icon::History), "from cache", cx, y) + tk.space.s2;
    }
    if s.redirects > 0 {
        let r = format!("{} redirect{}", s.redirects, if s.redirects == 1 { "" } else { "s" });
        cx += chip(ui, Some(Icon::CornerDownLeft), &r, cx, y) + tk.space.s2;
    }
    let ct = page.content_type.split(';').next().unwrap_or("").trim().to_string();
    chip(ui, None, &ct, cx, y);
    y += tk.space.s6 + tk.space.s8;

    // Pipeline timings: one neutral bar per stage, scaled to the slowest.
    let heading = tk.type_.heading;
    ui.label(&heading, "Pipeline", Rect::new(x, y, col_w, heading.line_height), p.text_primary, Align::Start, None);
    y += heading.line_height + tk.space.s3;
    let stages = [
        ("Fetch document", s.fetch, bytes(s.bytes)),
        ("Parse HTML", s.parse, format!("{} nodes", thousands(s.nodes))),
        ("Fetch + parse CSS", s.subresources, format!("{} sheets · {}", s.stylesheets, bytes(s.subresource_bytes))),
        ("Cascade", s.style, format!("{} elements", thousands(s.elements))),
    ];
    let max = stages.iter().map(|(_, d, _)| d.as_secs_f32()).fold(0.0001, f32::max);
    let label_w = 160.0;
    let value_w = 72.0;
    let note_w = 168.0;
    let bar_w = (col_w - label_w - value_w - note_w - tk.space.s4).max(tk.space.s8);
    let meta = tk.type_.meta;
    let badge = tk.type_.badge;
    for (name, d, note) in &stages {
        let row = Rect::new(x, y, col_w, tk.space.s8);
        ui.label(&meta, name, Rect::new(row.x, row.y, label_w, row.h), p.text_secondary, Align::Start, None);
        let track = Rect::new(row.x + label_w, row.center().y - 4.0, bar_w, 8.0);
        ui.fill(track, p.bg_surface, tk.radius.full);
        let fw = (d.as_secs_f32() / max * bar_w).max(2.0);
        ui.fill(Rect::new(track.x, track.y, fw, track.h), p.text_tertiary, tk.radius.full);
        let vr = Rect::new(track.right() + tk.space.s2, row.y, value_w, row.h);
        ui.label(&badge, &ms(*d), vr, p.text_primary, Align::End, None);
        ui.label(&meta, note, Rect::new(vr.right() + tk.space.s3, row.y, note_w - tk.space.s3, row.h), p.text_tertiary, Align::Start, Some(p.bg_canvas));
        y += row.h;
    }
    let total = format!("Total {} · {} style rules · {} selector matches", ms(s.total), thousands(s.style_rules), thousands(s.selectors_matched));
    ui.label(&meta, &total, Rect::new(x, y + tk.space.s1, col_w, 16.0), p.text_tertiary, Align::Start, Some(p.bg_canvas));
    y += tk.space.s6;
    if s.stylesheet_failures > 0 {
        let f = format!("{} stylesheet(s) failed to load", s.stylesheet_failures);
        ui.label(&meta, &f, Rect::new(x, y, col_w, 16.0), p.text_secondary, Align::Start, None);
        y += tk.space.s5;
    }

    // Outline: headings with their computed typography.
    let outline = page.outline(24);
    if !outline.is_empty() {
        y += tk.space.s8;
        ui.label(&heading, "Outline", Rect::new(x, y, col_w, heading.line_height), p.text_primary, Align::Start, None);
        y += heading.line_height + tk.space.s2;
        let title_style = tk.type_.title;
        for (level, text, node) in &outline {
            let indent = (*level as f32 - 1.0) * tk.space.s5;
            let row = Rect::new(x + indent, y, col_w - indent, tk.space.s8);
            let Some(cs) = page.styles.get(*node) else { continue };
            let sw = Rect::new(row.x, row.center().y - 5.0, 10.0, 10.0);
            let c = cs.color;
            ui.panel(sw, Color::rgba(c.r as f32 / 255.0, c.g as f32 / 255.0, c.b as f32 / 255.0, 1.0), tk.radius.xs * 0.5, p.border_strong);
            let info = format!("h{level} · {:.0}px {}", cs.font_size, cs.font_weight);
            let iw = ui.measure(&badge, &info).width;
            let ir = Rect::new(row.right() - iw, row.y, iw, row.h);
            ui.label(&badge, &info, ir, p.text_tertiary, Align::End, None);
            let tr = Rect::new(sw.right() + tk.space.s2, row.y, ir.x - sw.right() - tk.space.s5, row.h);
            ui.label(&title_style, text, tr, if *level == 1 { p.text_primary } else { p.text_secondary }, Align::Start, Some(p.bg_canvas));
            y += row.h;
        }
    }

    // Text preview.
    let preview = page.text_preview(3, 420);
    if !preview.is_empty() {
        y += tk.space.s8;
        ui.label(&heading, "Text", Rect::new(x, y, col_w, heading.line_height), p.text_primary, Align::Start, None);
        y += heading.line_height + tk.space.s2;
        let body = tk.type_.body.wrapped(col_w);
        for para in &preview {
            y += ui.text_at(&body, para, x, y, p.text_secondary).height + tk.space.s3;
        }
    }

    y += tk.space.s6;
    ui.hairline_h(x, y, col_w, p.border);
    y += tk.space.s3;
    ui.label(&meta, "Fetched, parsed and styled by Oxide. Layout and painting of the page itself arrive in Phase 3.", Rect::new(x, y, col_w, 16.0), p.text_tertiary, Align::Start, Some(p.bg_canvas));
    y += tk.space.s5;
    y - top + tk.space.s12
}

fn error_page(ui: &mut Ui, tab: &Tab, err: &PageError, frame: Rect, actions: &mut Vec<Action>) -> f32 {
    let tk = ui.theme.tokens;
    let p = *ui.theme.p();
    let col_w = 480.0f32.min(frame.w - tk.space.s12);
    let x = (frame.center().x - col_w * 0.5).round();
    let mut y = (frame.center().y - 96.0).round();
    let icon = match err {
        PageError::Net(oxide_net::NetError::Tls(_)) => Icon::Shield,
        _ => Icon::Globe,
    };
    ui.icon(icon, Rect::new(x, y, 24.0, 24.0), p.text_primary, tk.icon.rest_opacity, p.bg_canvas);
    y += tk.space.s10;
    let heading = tk.type_.heading;
    ui.label(&heading, err.title(), Rect::new(x, y, col_w, heading.line_height), p.text_primary, Align::Start, None);
    y += heading.line_height + tk.space.s2;
    let body = tk.type_.body.wrapped(col_w);
    let mut msg = err.to_string();
    if let Some(first) = msg.get(..1) {
        msg = first.to_uppercase() + &msg[1..];
    }
    y += ui.text_at(&body, &msg, x, y, p.text_secondary).height + tk.space.s2;
    let url_style = tk.type_.url;
    ui.label(&url_style, tab.url(), Rect::new(x, y, col_w, 16.0), p.text_tertiary, Align::Start, Some(p.bg_canvas));
    y += tk.space.s8;
    // Primary action: the accent's job.
    let title = tk.type_.title;
    let bw = ui.measure(&title, "Try again").width + tk.space.s8;
    let br = Rect::new(x, y, bw.ceil(), tk.space.s8);
    let resp = ui.interact(id(("retry", tab.id)), br, true);
    let fill = p.accent.shade(if ui.theme.mode == ThemeMode::Dark { 0.06 } else { -0.06 } * resp.hover_t);
    ui.fill(br.scale_center(1.0 - (1.0 - tk.state.pressed_scale) * resp.press_t), fill, tk.radius.md);
    ui.label(&title, "Try again", br, p.on_accent, Align::Center, None);
    if resp.focused {
        ui.focus_ring(br, tk.radius.md);
    }
    if resp.clicked {
        actions.push(Action::Run(Command::Reload));
    }
    frame.h
}
