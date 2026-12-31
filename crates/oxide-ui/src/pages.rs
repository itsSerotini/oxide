//! What is drawn inside a viewport frame until the engine can render real pages:
//! internal `oxide://` pages (the design-system specimen, new tab, about) and a
//! placeholder for web URLs.

use oxide_core::page::PageError;
use oxide_core::{LoadState, Tab};
use oxide_gfx::{Color, Point, Quad, Rect};

use crate::commands::Command;
use crate::icons::Icon;
use crate::motion::CubicBezier;
use crate::shell::{Action, Shell};
use crate::tokens::{Palette, Theme, ThemeMode};
use crate::ui::{Align, Ui, id};

pub fn draw(ui: &mut Ui, shell: &mut Shell, tab: &Tab, frame: Rect, radius: f32, actions: &mut Vec<Action>) {
    let tk = ui.theme.tokens;
    let p = *ui.theme.p();

    // Smooth, clamped page scrolling.
    // (Of a web page everything is in its own px, which the user may have made larger.)
    let zoom = if matches!(tab.load, LoadState::Loaded(_)) { shell.zoom_of(tab.id) } else { 1.0 };
    let view_h = frame.h / zoom;
    let content_h = shell.page_height.get(&tab.id).copied().unwrap_or(view_h);
    let max_scroll = (content_h - view_h).max(0.0);
    if (ui.input.scroll, ui.input.scroll_x) != (0.0, 0.0)
        && !shell.palette.open
        && !shell.arrange.is_open()
        && shell.select.is_none()
        && shell.picker.is_none()
        && shell.bar_menu.is_none()
        && let Some(m) = ui.input.mouse.filter(|m| frame.contains(*m))
        && !shell.over.iter().any(|r| r.contains(m))
        && !(tab.url().starts_with("oxide://settings") && shell.settings_page.takes_wheel(m))
    {
        if shell.drawn.contains_key(&tab.id) {
            let m = Point::new(m.x / zoom, m.y / zoom);
            crate::scrolling::wheel(shell, tab.id, m, (ui.input.scroll_x / zoom, ui.input.scroll / zoom));
        } else {
            *shell.page_scroll.entry(tab.id).or_insert(0.0) += ui.input.scroll;
        }
    }
    crate::scrolling::settle(shell);
    ui.wants_redraw |= shell.scrolling.waiting() || shell.scrolling.gliding();
    if (ui.input.scroll, ui.input.scroll_x) != (0.0, 0.0) {
        shell.coming_back.remove(&tab.id);
    }
    if tab.load_progress().is_none()
        && let Some(&(y, since)) = shell.coming_back.get(&tab.id)
    {
        shell.page_scroll.insert(tab.id, y);
        shell.scroll_jumps.insert(tab.id);
        if max_scroll >= y || since.elapsed() > std::time::Duration::from_secs(20) {
            shell.coming_back.remove(&tab.id);
        }
    }
    let target = shell.page_scroll.entry(tab.id).or_insert(0.0);
    *target = target.clamp(0.0, max_scroll);
    let target = *target;
    if tab.load_progress().is_none() && !shell.coming_back.contains_key(&tab.id) {
        shell.browser.note_scroll(tab.id, target);
    }
    let glides = shell.scroll_glides.contains(&tab.id);
    let took = match shell.scroll_jumps.remove(&tab.id) || shell.reduced_motion {
        true => 0.0,
        false if glides => crate::scrolling::GLIDE,
        false => tk.motion.scroll,
    };
    let scroll = ui.animate(id(("page.scroll", tab.id)), target, took);
    let arrived = scroll == target;
    // On the way there it moves by whole pixels of the screen, which most of the last
    // picture can move by too.
    let there = (scroll - target).abs() < 0.5;
    let dots = ui.scale * zoom;
    let scroll = match there {
        true if zoom == 1.0 => target.round(),
        true => (target * dots).round() / dots,
        false => (scroll * dots).round() / dots,
    };

    let width = shell.page_width.get(&tab.id).copied();
    let max_x = (width.unwrap_or(0.0) - frame.w / zoom).max(0.0);
    let target = shell.page_scroll_x.get(&tab.id).copied().unwrap_or(0.0).clamp(0.0, max_x);
    // (Before it is laid out nobody knows how far it goes.)
    if width.is_some() && shell.page_scroll_x.contains_key(&tab.id) {
        shell.page_scroll_x.insert(tab.id, target);
    }
    let across = ui.animate(id(("page.scroll.x", tab.id)), target, took);
    if glides && arrived && across == target && width.is_some() {
        shell.scroll_glides.remove(&tab.id);
    }
    let across = if (across - target).abs() < 0.5 { target } else { across };
    let across = (across * dots).round() / dots;

    let progress = tab.load_progress();
    let height = if tab.hibernated {
        hibernated(ui, tab, frame, actions)
    } else if progress.is_some() {
        view_h
    } else {
        match tab.url() {
            "oxide://tokens" => design_system(ui, frame, scroll),
            "oxide://newtab" => new_tab(ui, shell, frame),
            "oxide://about" => about(ui, frame, scroll),
            "oxide://blank" => frame.h,
            url if url == "oxide://settings" || url.starts_with("oxide://settings/") => {
                crate::settings_page::draw(ui, shell, (tab.id, url), frame, scroll, actions)
            }
            "oxide://history" => crate::library::history::draw(ui, shell, tab.id, frame, scroll, actions),
            "oxide://bookmarks" => crate::library::bookmarks::draw(ui, shell, tab.id, frame, scroll, actions),
            "oxide://passwords" => crate::library::passwords::draw(ui, shell, tab.id, frame, scroll, actions),
            _ if matches!(tab.load, LoadState::Loaded(_)) => {
                let before = ui.begin_zoom(zoom);
                ui.begin_page(crate::chrome::LAYER_BASE);
                let height = web(ui, shell, tab, frame.zoomed(1.0 / zoom), (across, scroll), actions);
                ui.end_page();
                ui.end_zoom(before);
                height
            }
            _ => {
                ui.begin_page(crate::chrome::LAYER_BASE);
                let height = web(ui, shell, tab, frame, (0.0, 0.0), actions);
                ui.end_page();
                height
            }
        }
    };
    shell.page_height.insert(tab.id, height);

    // A page whose script won't yield: offer to wait or stop it.
    if shell.browser.is_unresponsive(tab.id) {
        unresponsive_bar(ui, tab, frame, actions);
    }

    // Scrollbar: appears only when content overflows.
    if height > view_h + 1.0 {
        let track = frame.inset(tk.space.s1);
        let thumb_h = (view_h / height * track.h).max(tk.space.s8);
        let thumb_y = track.y + (scroll / (height - view_h)) * (track.h - thumb_h);
        let r = Rect::new(track.right() - tk.space.s1, thumb_y, tk.space.s1, thumb_h);
        ui.fill(r, p.text_tertiary.fade(0.35), tk.radius.full);
    }
    if max_x > 0.5 && !shell.no_bar_x.contains(&tab.id) && matches!(tab.load, LoadState::Loaded(_)) {
        let (track, view_w) = (frame.inset(tk.space.s1), frame.w / zoom);
        let w = (view_w / (view_w + max_x) * track.w).max(tk.space.s8);
        let r = Rect::new(track.x + across / max_x * (track.w - w), track.bottom() - tk.space.s1, w, tk.space.s1);
        ui.fill(r, p.text_tertiary.fade(0.35), tk.radius.full);
    }

    // Load progress: the accent's main job.
    if let Some(prog) = progress {
        let eased = tk.motion.curve.eval(prog);
        let w = (frame.w - 2.0 * radius) * eased;
        ui.fill(Rect::new(frame.x + radius, frame.y, w, tk.size.progress), p.accent, tk.radius.full);
        ui.wants_redraw = true;
    }
    ui.set_layer(crate::chrome::LAYER_BASE);
}

/// A floating bar over a page that stopped responding: *Wait* restarts the watchdog's
/// clocks, *Stop page* ends the renderer. Drawn on the overlay layer so page text can't
/// paint over it, and registered after the page so it wins hit testing.
fn unresponsive_bar(ui: &mut Ui, tab: &Tab, frame: Rect, actions: &mut Vec<Action>) {
    let tk = ui.theme.tokens;
    let p = *ui.theme.p();
    ui.set_layer(crate::chrome::LAYER_OVERLAY);

    let title = tk.type_.title;
    let meta = tk.type_.meta;
    let (stop_label, wait_label) = ("Stop page", "Wait");
    let stop_w = (ui.measure(&title, stop_label).width + tk.space.s8).ceil();
    let wait_w = (ui.measure(&title, wait_label).width + tk.space.s8).ceil();
    let w = (frame.w - 2.0 * tk.space.s4).min(560.0);
    let h = tk.space.s12;
    let bar = Rect::new((frame.center().x - w * 0.5).round(), frame.y + tk.space.s4, w, h);
    ui.quad(Quad::shadow(bar.translate(0.0, 2.0), tk.radius.md, 12.0, p.shadow));
    ui.panel(bar, p.bg_elevated, tk.radius.md, p.border_strong);
    // Swallow pointer input over the bar so it doesn't reach the page underneath.
    ui.interact(id(("hang.bar", tab.id)), bar, false);

    let icon = Rect::new(bar.x + tk.space.s4, bar.center().y - tk.icon.size * 0.5, tk.icon.size, tk.icon.size);
    ui.icon(Icon::History, icon, p.text_primary, tk.icon.rest_opacity, p.bg_elevated);
    let text_x = icon.right() + tk.space.s3;
    let buttons_w = stop_w + wait_w + tk.space.s2 + tk.space.s2;
    let text_w = (bar.right() - buttons_w - tk.space.s2 - text_x).max(0.0);
    ui.label(
        &title,
        "This page isn't responding",
        Rect::new(text_x, bar.y + tk.space.s1, text_w, title.line_height),
        p.text_primary,
        Align::Start,
        Some(p.bg_elevated),
    );
    ui.label(
        &meta,
        "A script is keeping it busy.",
        Rect::new(text_x, bar.y + tk.space.s1 + title.line_height + 2.0, text_w, meta.line_height),
        p.text_secondary,
        Align::Start,
        Some(p.bg_elevated),
    );

    let bh = tk.space.s8;
    let by = bar.center().y - bh * 0.5;
    let stop_r = Rect::new(bar.right() - tk.space.s2 - stop_w, by, stop_w, bh);
    let wait_r = Rect::new(stop_r.x - tk.space.s2 - wait_w, by, wait_w, bh);

    // Secondary: keep waiting.
    let resp = ui.interact(id(("hang.wait", tab.id)), wait_r, true);
    let fill = ui.theme.interactive_fill(p.bg_surface, resp.hover_t, resp.press_t);
    ui.panel(wait_r.scale_center(1.0 - (1.0 - tk.state.pressed_scale) * resp.press_t), fill, tk.radius.md, p.border_strong);
    ui.label(&title, wait_label, wait_r, p.text_primary, Align::Center, None);
    if resp.focused {
        ui.focus_ring(wait_r, tk.radius.md);
    }
    if resp.clicked {
        actions.push(Action::PageHang { tab: tab.id, stop: false });
    }

    // Primary: stop the page (the accent's job).
    let resp = ui.interact(id(("hang.stop", tab.id)), stop_r, true);
    let fill = p.accent.shade(if ui.theme.mode == ThemeMode::Dark { 0.06 } else { -0.06 } * resp.hover_t);
    ui.fill(stop_r.scale_center(1.0 - (1.0 - tk.state.pressed_scale) * resp.press_t), fill, tk.radius.md);
    ui.label(&title, stop_label, stop_r, p.on_accent, Align::Center, None);
    if resp.focused {
        ui.focus_ring(stop_r, tk.radius.md);
    }
    if resp.clicked {
        actions.push(Action::PageHang { tab: tab.id, stop: true });
    }

    ui.set_layer(crate::chrome::LAYER_BASE);
}

fn hibernated(ui: &mut Ui, tab: &Tab, frame: Rect, actions: &mut Vec<Action>) -> f32 {
    let tk = ui.theme.tokens;
    let p = *ui.theme.p();
    let resp = ui.interact(id(("wake", tab.id)), frame, false);
    let c = frame.center();
    let ir = Rect::new(c.x - 12.0, c.y - tk.space.s12, 24.0, 24.0);
    ui.icon(Icon::Moon, ir, p.text_primary, tk.icon.rest_opacity, p.bg_canvas);
    let style = tk.type_.title;
    ui.label(
        &style,
        "This tab is hibernating",
        Rect::new(frame.x, c.y - tk.space.s4, frame.w, tk.space.s5),
        p.text_primary,
        Align::Center,
        None,
    );
    let meta = tk.type_.meta;
    ui.label(
        &meta,
        "Its renderer was discarded to save memory. Click to wake it.",
        Rect::new(frame.x, c.y + tk.space.s2, frame.w, tk.space.s5),
        p.text_secondary,
        Align::Center,
        None,
    );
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

/// What a private window is and what it isn't.
fn private_tab(ui: &mut Ui, frame: Rect) -> f32 {
    let tk = ui.theme.tokens;
    let p = *ui.theme.p();
    let c = frame.center();
    let (heading, body) = (tk.type_.heading, tk.type_.body);
    let lines = [
        "When this window closes, Oxide forgets what was done in it: the pages, what sites kept,",
        "the list of downloads and the settings that were changed.",
        "Files you download and bookmarks you make stay.",
        "",
        "Sites, your employer or school and your internet provider still see what they always see.",
    ];
    let step = body.line_height + tk.space.s1;
    let top = (c.y - (lines.len() as f32 * step + heading.line_height + 60.0) * 0.5).max(frame.y + tk.space.s4).round();
    ui.icon(Icon::EyeOff, Rect::new((c.x - 20.0).round(), top, 40.0, 40.0), p.text_primary, 1.0, p.bg_canvas);
    let mut y = top + 40.0 + tk.space.s4;
    ui.label(&heading, "Private window", Rect::new(frame.x, y, frame.w, heading.line_height), p.text_primary, Align::Center, None);
    y += heading.line_height + tk.space.s4;
    for l in lines {
        ui.label(&body, l, Rect::new(frame.x + tk.space.s4, y, frame.w - tk.space.s8, step), p.text_secondary, Align::Center, None);
        y += step;
    }
    frame.h
}

fn new_tab(ui: &mut Ui, shell: &Shell, frame: Rect) -> f32 {
    if shell.private {
        return private_tab(ui, frame);
    }
    let tk = ui.theme.tokens;
    let p = *ui.theme.p();
    let c = frame.center();
    let heading = tk.type_.heading;
    let mark = 56.0;
    let mark_y = c.y - tk.space.s12 - tk.space.s4 - mark;
    crate::brand::draw(ui, crate::brand::Brand::Mark, Rect::new((c.x - mark * 0.5).round(), mark_y.round(), mark, mark), 1.0);
    ui.label(&heading, "Oxide", Rect::new(frame.x, c.y - tk.space.s12, frame.w, heading.line_height), p.text_tertiary, Align::Center, None);
    // "Ctrl K  to search, open or run a command" centred as one line.
    let Some(keys) = crate::settings::keys::of(&shell.settings, Command::Palette).into_iter().next() else { return frame.h };
    let keys = keys.caps();
    let body = tk.type_.body;
    let rest = "to search tabs, open an address or run a command";
    let rw = ui.measure(&body, rest).width;
    let widths: f32 = keys.iter().map(|k| ui.measure(&tk.type_.badge, k).width + tk.space.s3 + tk.space.s1).sum();
    let total = widths + tk.space.s1 + rw;
    let mut x = (c.x - total * 0.5).round();
    let cy = c.y;
    for k in keys {
        x += keycap(ui, k, x, cy) + tk.space.s1;
    }
    x += tk.space.s1;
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
    ui.label(&url_style, &oxide_core::shown_url(tab.url()), Rect::new(x, y, col_w, 16.0), p.text_tertiary, Align::Start, Some(p.bg_canvas));
    y += tk.space.s6;
    let heading = tk.type_.heading;
    let host = oxide_core::site_name(tab.url());
    ui.label(&heading, &host, Rect::new(x, y, col_w, heading.line_height), p.text_primary, Align::Start, Some(p.bg_canvas));
    y += heading.line_height + tk.space.s2;
    let body = tk.type_.body.wrapped(col_w);
    let m = ui.text_at(&body, "This tab hasn't been loaded yet. Press Ctrl R to load it.", x, y, p.text_secondary);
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
    let mark = display.line_height;
    crate::brand::draw(ui, crate::brand::Brand::Mark, Rect::new(x, y, mark, mark), 1.0);
    let tx = x + mark + tk.space.s3;
    ui.label(&display, "Oxide", Rect::new(tx, y, col_w - (tx - x), display.line_height), p.text_primary, Align::Start, None);
    y += display.line_height + tk.space.s2;
    let url = tk.type_.url;
    let version = concat!("Version ", env!("CARGO_PKG_VERSION"));
    ui.label(&url, version, Rect::new(x, y, col_w, 16.0), p.text_tertiary, Align::Start, None);
    y += tk.space.s8;
    let body = tk.type_.body.wrapped(col_w);
    for para in [
        "A browser written from scratch in Rust. The chrome you are looking at is drawn by oxide-gfx: \
         SDF rounded rectangles, hairlines, capsule-stroked icons and glyphon text, composited by wgpu.",
        "Pages are fetched by oxide-net (HTTP/1.1 and HTTP/2 over rustls), parsed and styled by \
         oxide-html and oxide-css (a parallel cascade), laid out by oxide-layout (block, inline, flex, \
         grid, tables) and run their scripts in oxide-js (V8), in processes locked in a sandbox.",
        "It is young: many sites work well, others don't yet. What comes next is in NEXT_STEPS.md, in Oxide's \
         repository on GitHub.",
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
    ui.label(
        &meta,
        note,
        Rect::new(x + hw + tk.space.s3, *y + 6.0, w - hw - tk.space.s3, 16.0),
        p.text_tertiary,
        Align::Start,
        Some(p.bg_canvas),
    );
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
    for (i, (name, c)) in
        [("canvas", p.bg_canvas), ("sidebar", p.bg_sidebar), ("surface", p.bg_surface), ("elevated", p.bg_elevated), ("hover", p.bg_hover)]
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
    for (i, (name, hov, press, focus)) in
        [("default", 0.0, 0.0, false), ("hover", 1.0, 0.0, false), ("pressed", 1.0, 1.0, false), ("focus-visible", 0.0, 0.0, true)]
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
        ui.label(
            &badge,
            icon.name(),
            Rect::new(cell.x + tk.space.s1, cell.y + 32.0, cell.w - tk.space.s2, 16.0),
            p.text_tertiary,
            Align::Center,
            Some(bg),
        );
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
// Web pages: laid out and painted by oxide-layout.

fn web(ui: &mut Ui, shell: &mut Shell, tab: &Tab, frame: Rect, scroll: (f32, f32), actions: &mut Vec<Action>) -> f32 {
    match &tab.load {
        LoadState::Loaded(page) => {
            // Painting shapes text with the UI's text system: it needs the page's fonts too.
            crate::webview::register_fonts(ui.text, page);
            let worker = shell.layout_worker.as_mut();
            let Some(list) =
                crate::webview::layout_for(&mut shell.layouts, worker, tab.id, tab.nav, page, frame.w, frame.h, ui.text, ui.clock)
            else {
                // A new page's first layout is still being computed: show its canvas.
                ui.fill(frame, oxide_gfx::Color::WHITE, 0.0);
                return frame.h;
            };
            // Media queries and viewport units follow the size the page is shown at.
            let (vw, vh) = (frame.w.round(), frame.h.round());
            actions.push(Action::PageViewport { tab: tab.id, nav: tab.nav, width: vw, height: vh });
            // The page's geometry APIs answer from this layout and scroll position.
            actions.push(Action::PageGeometry { tab: tab.id, nav: tab.nav, list: crate::shell::LayoutRef(list.clone()) });
            actions.push(Action::PageScroll { tab: tab.id, nav: tab.nav, x: scroll.0, y: scroll.1 });
            shell.page_width.insert(tab.id, list.width);
            // (Where only scripts scroll there is nothing to show.)
            if list.geometry.locked_x {
                shell.no_bar_x.insert(tab.id)
            } else {
                shell.no_bar_x.remove(&tab.id)
            };
            // Everything the page emits from here on is withdrawn while the picker is on.
            let first_action = actions.len();
            shell.scrolling.limit(tab.id, tab.nav, list.revision, &list.geometry);
            ui.wants_redraw |= shell.scrolling.gliding();
            let at = shell.scrolling.positions(tab.id, tab.nav);
            let of = |n| at.get(&n).copied().unwrap_or_default();
            let scrolled = oxide_layout::Scrolled { page: scroll, viewport: (frame.w, frame.h), of: &of };
            let mut embeds = Vec::new();
            shell.views.insert(tab.id, (frame, scroll));
            let selection = shell.selections.entry(tab.id).or_default().of_page(tab.nav);
            let height = crate::webview::paint_safely(
                ui,
                (tab.id, tab.nav),
                page,
                &list,
                frame,
                &scrolled,
                actions,
                &mut embeds,
                selection,
                shell.find.hits(tab.id, tab.nav),
                &mut shell.failed,
            );
            crate::webview::keep_moving(ui, &mut shell.layouts, tab.id, page, frame, &scrolled);
            let mut rects = Vec::new();
            let top = ui.layer();
            frames(ui, shell, tab.id, tab.nav, embeds, actions, &mut rects);
            ui.begin_page(top);
            shell.frame_rects.insert(tab.id, rects);
            crate::devtools::page_overlay(ui, shell, tab.id, page, &list, frame, &scrolled, actions, first_action);
            height
        }
        LoadState::Failed(err) => error_page(ui, tab, err, frame, actions),
        LoadState::Loading { .. } => frame.h,
        LoadState::Unloaded => placeholder(ui, tab, frame),
    }
}

/// Draws the frames shown by `parent`'s `<iframe>` boxes (and theirs, recursively).
/// Each is laid out and painted like a page, at its box's size, with its own scroll
/// position and input. `rects` collects where each was drawn, outermost first.
fn frames(
    ui: &mut Ui,
    shell: &mut Shell,
    parent: oxide_core::TabId,
    parent_nav: u64,
    embeds: Vec<crate::webview::Embed>,
    actions: &mut Vec<Action>,
    rects: &mut Vec<(oxide_core::TabId, Rect)>,
) {
    for e in embeds {
        let Some(f) = shell.frames.frame_at(parent, parent_nav, e.node) else { continue };
        let (id, nav, load) = (f.id, f.nav, f.load.clone());
        // Something of the page around it may be on top, where the pointer is.
        let topmost = |m: Point| shell.with_scrolled(parent, |l, s| l.hit_at_scrolled(m.x - e.page.0, m.y - e.page.1, s)).flatten();
        let top = ui.input.mouse.and_then(topmost);
        let (around, around_cut) = (ui.clip(), ui.cut());
        ui.begin_page(e.layer);
        if let Some((to, clip)) = e.turn {
            ui.push_clip(clip.0);
            ui.push_cut(clip.1);
            ui.begin_turn(to);
        }
        let prev = ui.push_clip(e.clip.intersect(&e.rect));
        ui.push_cut(e.cut);
        let visible = e.rect.intersect(&ui.clip());
        let was_covered = ui.covered;
        ui.covered |= ui.input.mouse.is_some_and(|m| visible.contains(m)) && top != Some(e.node);
        let turned = ui.turned();
        match turned {
            Some(t) => shell.turned.insert(id, t),
            None => shell.turned.remove(&id),
        };
        if visible.w > 0.0 && visible.h > 0.0 && !ui.covered {
            rects.push((id, turned.map_or(visible, |t| crate::ui::mapped(&t, visible))));
        }
        match load {
            oxide_core::frames::FrameLoad::Loaded(page) => {
                crate::webview::register_fonts(ui.text, &page);
                let worker = shell.layout_worker.as_mut();
                match crate::webview::layout_for(&mut shell.layouts, worker, id, nav, &page, e.rect.w, e.rect.h, ui.text, ui.clock) {
                    None => ui.fill(e.rect, Color::WHITE, 0.0),
                    Some(list) => {
                        let (vw, vh) = (e.rect.w.round(), e.rect.h.round());
                        actions.push(Action::PageViewport { tab: id, nav, width: vw, height: vh });
                        let max = (list.height - e.rect.h).max(0.0);
                        let max_x = (list.width - e.rect.w).max(0.0);
                        shell.page_width.insert(id, list.width);
                        let at =
                            |m: &std::collections::HashMap<_, f32>, max: f32| m.get(&id).copied().unwrap_or(0.0).clamp(0.0, max).round();
                        let to = (at(&shell.page_scroll_x, max_x), at(&shell.page_scroll, max));
                        // (Only scripts move frames smoothly.)
                        let glides = !shell.scroll_jumps.remove(&id) && !shell.reduced_motion && shell.scroll_glides.contains(&id);
                        let took = if glides { crate::scrolling::GLIDE } else { 0.0 };
                        let scroll = (
                            ui.animate(crate::ui::id(("frame.scroll.x", id)), to.0, took),
                            ui.animate(crate::ui::id(("frame.scroll", id)), to.1, took),
                        );
                        if scroll == to {
                            shell.scroll_glides.remove(&id);
                        }
                        let scroll = (scroll.0.round(), scroll.1.round());
                        actions.push(Action::PageGeometry { tab: id, nav, list: crate::shell::LayoutRef(list.clone()) });
                        actions.push(Action::PageScroll { tab: id, nav, x: scroll.0, y: scroll.1 });
                        shell.scrolling.limit(id, nav, list.revision, &list.geometry);
                        ui.wants_redraw |= shell.scrolling.gliding();
                        let at = shell.scrolling.positions(id, nav);
                        let of = |n| at.get(&n).copied().unwrap_or_default();
                        let scrolled = oxide_layout::Scrolled { page: scroll, viewport: (e.rect.w, e.rect.h), of: &of };
                        let mut inner = Vec::new();
                        shell.views.insert(id, (e.rect, scroll));
                        let selection = shell.selections.entry(id).or_default().of_page(nav);
                        let h = crate::webview::paint_safely(
                            ui,
                            (id, nav),
                            &page,
                            &list,
                            e.rect,
                            &scrolled,
                            actions,
                            &mut inner,
                            selection,
                            shell.find.hits(id, nav),
                            &mut shell.failed,
                        );
                        crate::webview::keep_moving(ui, &mut shell.layouts, id, &page, e.rect, &scrolled);
                        shell.page_height.insert(id, h);
                        frames(ui, shell, id, nav, inner, actions, rects);
                    }
                }
            }
            oxide_core::frames::FrameLoad::Loading => ui.fill(e.rect, Color::WHITE, 0.0),
            // An ad that isn't there, or a file that was saved, needs no words.
            oxide_core::frames::FrameLoad::Failed(PageError::Net(oxide_net::NetError::Blocked) | PageError::File(_)) => {}
            oxide_core::frames::FrameLoad::Failed(err) => {
                // A quiet notice in the frame's box; the page around it keeps working.
                let p = *ui.theme.p();
                let tk = ui.theme.tokens;
                ui.fill(e.rect, p.bg_surface, 0.0);
                let style = tk.type_.meta;
                let r = e.rect.inset(tk.space.s2);
                ui.label(
                    &style,
                    err.title(),
                    Rect::new(r.x, r.y, r.w, style.line_height),
                    p.text_secondary,
                    Align::Start,
                    Some(p.bg_surface),
                );
            }
        }
        ui.covered = was_covered;
        ui.restore_clip(prev);
        if e.turn.is_some() {
            ui.end_turn(crate::ui::id(("frame.turn", id)));
            ui.restore_clip(around);
        }
        ui.set_cut(around_cut);
    }
}

fn error_page(ui: &mut Ui, tab: &Tab, err: &PageError, frame: Rect, actions: &mut Vec<Action>) -> f32 {
    let tk = ui.theme.tokens;
    let p = *ui.theme.p();
    let col_w = 480.0f32.min(frame.w - tk.space.s12);
    let x = (frame.center().x - col_w * 0.5).round();
    let mut y = (frame.center().y - 96.0).round();
    let icon = match err {
        PageError::Net(oxide_net::NetError::Tls(_)) => Icon::Shield,
        PageError::Crashed(_) => Icon::RotateCw,
        PageError::Stopped(_) => Icon::History,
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
    ui.label(&url_style, &oxide_core::shown_url(tab.url()), Rect::new(x, y, col_w, 16.0), p.text_tertiary, Align::Start, Some(p.bg_canvas));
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
    if let PageError::Net(oxide_net::NetError::HttpsOnly(_)) = err {
        let label = "Open without protection";
        let w = crate::widgets::button_width(ui, label);
        let r = Rect::new(br.right() + tk.space.s2, y, w, br.h);
        if crate::widgets::button(ui, id(("plain", tab.id)), r, label, false, true) {
            actions.push(Action::AllowPlain(tab.id));
        }
        y += br.h + tk.space.s4;
        let note = "Others on the network could then read and change what you see and send there. Oxide remembers this for the site; you can take it back in its permissions.";
        ui.text_at(&tk.type_.meta.wrapped(col_w), note, x, y, p.text_tertiary);
    }
    frame.h
}
