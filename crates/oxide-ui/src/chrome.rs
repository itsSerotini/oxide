//! The browser chrome: sidebar, compact top bar, framed viewport and command palette.
//! Pure layout + paint; every state change is emitted as an [`Action`].

use oxide_core::{GroupId, SecurityState, Tab, title_for_url};
use oxide_gfx::{Color, Quad, Rect};

use crate::commands::Command;
use crate::icons::Icon;
use crate::pages;
use crate::palette::Target;
use crate::shell::{Action, Shell, WindowAction};
use crate::ui::{Align, CursorKind, Ui, id};

pub const LAYER_BASE: usize = 0;
/// Above the layers pages use (`Ui::begin_page`).
pub const LAYER_OVERLAY: usize = crate::ui::PAGE_LAYERS;

/// Builds one frame of chrome for a `w`×`h` logical window.
pub fn build(ui: &mut Ui, shell: &mut Shell, w: f32, h: f32, actions: &mut Vec<Action>) {
    let _span = tracing::trace_span!("ui.build").entered();
    let tk = ui.theme.tokens;
    let slow = tk.motion.slow;

    let zen_t = ui.animate(id("zen"), if shell.zen { 1.0 } else { 0.0 }, slow);
    let open = shell.sidebar_open && !shell.zen;
    let sb_t = ui.animate(id("sidebar"), if open { 1.0 } else { 0.0 }, slow);
    let sidebar_w = (shell.sidebar_width * sb_t).round();
    let top_h = (tk.size.titlebar * (1.0 - zen_t)).round();
    let framed = sb_t * (1.0 - zen_t);
    let inset = (tk.size.viewport_inset * framed).round();
    let radius = tk.radius.md * framed;

    ui.set_layer(LAYER_BASE);
    shell.shield_button = Rect::default();

    // Viewport frame(s), with DevTools docked underneath when open.
    // Pages record where they're drawn as they paint (select popups anchor to them).
    shell.drawn = std::mem::take(&mut shell.views);
    let area = Rect::new(sidebar_w, top_h, w - sidebar_w - inset, h - top_h - inset);
    crate::devtools::begin_frame(shell);
    let dock_t = ui.animate(id("devtools"), if shell.devtools.open { 1.0 } else { 0.0 }, tk.motion.base);
    let (page_area, dock) = crate::devtools::split(&shell.devtools, area, dock_t, tk.space.s1);
    if let Some(dock) = dock {
        crate::devtools::draw(ui, shell, dock, tk.radius.md * framed.max(0.5), actions);
    }
    viewport(ui, shell, page_area, radius, framed, actions);

    if top_h > 0.5 {
        top_bar(ui, shell, Rect::new(sidebar_w, top_h - tk.size.titlebar, w - sidebar_w, tk.size.titlebar), sb_t, actions);
    }
    if sidebar_w > 0.5 {
        sidebar(ui, shell, Rect::new(0.0, 0.0, sidebar_w, h), actions);
    }

    ui.set_layer(LAYER_OVERLAY);
    crate::downloads::draw(ui, shell, w, h, actions);
    crate::shield::draw(ui, shell, w, actions);
    crate::updates::draw(ui, shell, w, h, actions);
    crate::select_popup::draw(ui, shell, w, h, actions);
    crate::page_menu::draw(ui, shell, w, h, actions);
    palette(ui, shell, w, h, actions);
    crate::clear_data::draw(ui, shell, w, h, actions);
    ui.set_layer(LAYER_BASE);
}

// ---------------------------------------------------------------------------------------
// Favicons

fn favicon(ui: &mut Ui, url: &str, r: Rect, bg: Color, opacity: f32) {
    let p = *ui.theme.p();
    // Oxide's own pages wear the brand mark; the design-system page keeps its icon.
    if matches!(url, "oxide://newtab" | "oxide://about") {
        crate::brand::draw(ui, crate::brand::Brand::mark_for(r.w), r, opacity);
        return;
    }
    let internal = match url {
        "oxide://tokens" => Some(Icon::Layers),
        u if u.starts_with("oxide://") => Some(Icon::Shield),
        _ => None,
    };
    if let Some(icon) = internal {
        ui.icon(icon, r, p.text_primary, 0.8 * opacity, bg);
        return;
    }
    // Monogram until favicons can be fetched (Phase 2).
    let host = title_for_url(url);
    let letter = host.chars().find(|c| c.is_alphanumeric()).unwrap_or('?').to_ascii_uppercase();
    let hue = p.monogram[(id(&host) % p.monogram.len() as u64) as usize];
    let tile = bg.mix(hue, 0.22);
    ui.fill(r, tile.fade(opacity), ui.theme.tokens.radius.xs);
    let mut buf = [0u8; 4];
    let s = letter.encode_utf8(&mut buf);
    let style = ui.theme.tokens.type_.label;
    ui.label(&style, s, r, hue.mix(p.text_primary, 0.35).fade(opacity), Align::Center, None);
}

// ---------------------------------------------------------------------------------------
// Sidebar

fn sidebar(ui: &mut Ui, shell: &mut Shell, clip: Rect, actions: &mut Vec<Action>) {
    let tk = ui.theme.tokens;
    let p = *ui.theme.p();
    let full = shell.sidebar_width;
    let pad = tk.space.s2;
    // Slide rather than squash while collapsing.
    let r = Rect::new(clip.w - full, 0.0, full, clip.h);
    let prev_clip = ui.push_clip(clip);
    let bg = p.bg_sidebar;

    // Row 1: window drag strip with navigation controls.
    let row = Rect::new(r.x + pad, 0.0, full - 2.0 * pad, tk.size.titlebar);
    ui.drag_region(Rect::new(r.x, 0.0, full, tk.size.titlebar));
    let b = tk.size.icon_button;
    let by = row.y + ((row.h - b) * 0.5).round();
    let mut x = row.x + if shell.native_traffic_lights { 76.0 } else { 0.0 };
    if ui.icon_button(id("sb.toggle"), Icon::PanelLeft, Rect::new(x, by, b, b), bg, true).clicked {
        actions.push(Action::Run(Command::ToggleSidebar));
    }
    x = row.right();
    let tab = shell.browser.active_tab();
    let (can_back, can_fwd) = tab.map_or((false, false), |t| (t.can_go_back(), t.can_go_forward()));
    for (key, icon, cmd, enabled) in [
        ("sb.reload", Icon::RotateCw, Command::Reload, tab.is_some()),
        ("sb.fwd", Icon::ArrowRight, Command::Forward, can_fwd),
        ("sb.back", Icon::ArrowLeft, Command::Back, can_back),
    ] {
        x -= b;
        if ui.icon_button(id(key), icon, Rect::new(x, by, b, b), bg, enabled).clicked {
            actions.push(Action::Run(cmd));
        }
        x -= tk.space.s1;
    }

    // Omnibox field.
    let mut y = tk.size.titlebar;
    let field = Rect::new(r.x + pad, y, full - 2.0 * pad, tk.size.omnibox);
    omnibox_field(ui, shell, field, actions);
    y += tk.size.omnibox + tk.space.s3;

    // Essentials.
    let gap = tk.space.s2;
    let cols = shell.browser.essentials.len().max(1) as f32;
    let tile_w = ((full - 2.0 * pad - gap * (cols - 1.0)) / cols).floor();
    let active = shell.browser.workspace().active;
    for (i, t) in shell.browser.essentials.iter().enumerate() {
        let tr = Rect::new(r.x + pad + i as f32 * (tile_w + gap), y, tile_w, tk.size.essential);
        let resp = ui.interact(id(("ess", t.id)), tr, true);
        let is_active = active == Some(t.id);
        let base = if is_active { p.bg_elevated } else { p.bg_surface };
        let fill = ui.theme.interactive_fill(base, resp.hover_t, resp.press_t);
        let tr2 = tr.scale_center(1.0 - (1.0 - tk.state.pressed_scale) * resp.press_t);
        let border = if is_active { p.border_strong } else { p.border };
        ui.panel(tr2, fill, tk.radius.md, border);
        let fav = Rect::new(0.0, 0.0, tk.icon.size, tk.icon.size);
        let c = tr2.center();
        favicon(ui, t.url(), fav.translate(c.x - 8.0, c.y - 8.0), fill, 1.0);
        if t.audible {
            let dot = Rect::new(tr2.right() - 10.0, tr2.y + 6.0, 4.0, 4.0);
            let col = if t.muted { p.text_tertiary } else { p.text_secondary };
            ui.fill(dot, col, tk.radius.full);
        }
        if resp.focused {
            ui.focus_ring(tr, tk.radius.md);
        }
        if resp.press_started || (resp.clicked && resp.focused) {
            actions.push(Action::Activate(t.id));
        }
    }
    y += tk.size.essential + tk.space.s4;

    // Workspace header.
    let header = Rect::new(r.x + pad, y, full - 2.0 * pad, tk.size.group_header);
    let name = shell.browser.workspace().name.to_uppercase();
    let label_r = Rect::new(header.x + tk.space.s2, header.y, header.w - b - tk.space.s2, header.h);
    let label = tk.type_.label;
    ui.label(&label, &name, label_r, p.text_tertiary, Align::Start, Some(bg));
    let plus = Rect::new(header.right() - b, header.y, b, header.h);
    if ui.icon_button(id("sb.newtab"), Icon::Plus, plus, bg, true).clicked {
        actions.push(Action::OpenPalette(None, Target::NewTab));
    }
    y += tk.size.group_header + tk.space.s1;

    // Tab list (scrollable).
    let footer_h = tk.size.sidebar_footer;
    let list = Rect::new(r.x, y, full, (r.bottom() - footer_h - y).max(0.0));
    let content_h = tab_list(ui, shell, list, actions);
    let max_scroll = (content_h - list.h).max(0.0);
    if ui.input.mouse.is_some_and(|m| list.contains(m)) && ui.input.scroll != 0.0 {
        shell.list_scroll = (shell.list_scroll + ui.input.scroll).clamp(0.0, max_scroll);
    }
    shell.list_scroll = shell.list_scroll.min(max_scroll);
    if shell.list_scroll > 0.5 {
        ui.hairline_h(list.x + pad, list.y, list.w - 2.0 * pad, p.border);
    }

    // Footer: workspaces, perf badge, appearance.
    let foot = Rect::new(r.x + pad, r.bottom() - footer_h, full - 2.0 * pad, footer_h);
    ui.hairline_h(r.x + pad, foot.y, full - 2.0 * pad, p.border);
    let fy = foot.y + ((foot.h - b) * 0.5).round();
    let n_ws = shell.browser.workspaces.len();
    for i in 0..n_ws {
        let br = Rect::new(foot.x + i as f32 * (b + tk.space.s1), fy, b, b);
        let resp = ui.interact(id(("ws", i)), br, true);
        let fill = ui.theme.interactive_fill(bg, 1.0, resp.press_t);
        ui.fill(br, bg.with_alpha(0.0).mix(fill, resp.hover_t), tk.radius.sm);
        let is_active = shell.browser.active_workspace == i;
        let dot = 8.0;
        let dr = Rect::new(br.center().x - dot * 0.5, br.center().y - dot * 0.5, dot, dot);
        if is_active {
            ui.fill(dr, p.text_primary, tk.radius.full);
        } else {
            let c = bg.over(p.text_tertiary.fade(0.6 + 0.4 * resp.hover_t));
            ui.quad(Quad::rect(dr, Color::TRANSPARENT).radius(tk.radius.full).border(1.5, c));
        }
        if resp.focused {
            ui.focus_ring(br, tk.radius.sm);
        }
        if resp.clicked {
            actions.push(Action::Run(Command::SwitchWorkspace(i)));
        }
    }
    let mut x = foot.right() - b;
    let theme_icon = if ui.theme.mode == crate::tokens::ThemeMode::Dark { Icon::Sun } else { Icon::Moon };
    if ui.icon_button(id("sb.theme"), theme_icon, Rect::new(x, fy, b, b), bg, true).clicked {
        actions.push(Action::Run(Command::ToggleTheme));
    }
    x -= b + tk.space.s1;
    if ui.icon_button(id("sb.palette"), Icon::Command, Rect::new(x, fy, b, b), bg, true).clicked {
        actions.push(Action::OpenPalette(None, Target::NewTab));
    }
    x -= b + tk.space.s1;
    if crate::downloads::button(ui, &shell.downloads, Rect::new(x, fy, b, b), bg) {
        actions.push(Action::Run(Command::Downloads));
    }
    // Frame-time badge: CPU cost of the last frame, plus FPS while animating.
    let mut badge = String::with_capacity(24);
    use std::fmt::Write as _;
    let _ = write!(badge, "{:.1} ms", shell.perf.build_ms + shell.perf.encode_ms);
    let ws_end = foot.x + n_ws as f32 * (b + tk.space.s1);
    let badge_r = Rect::new(ws_end + tk.space.s1, foot.y, x - ws_end - tk.space.s2, foot.h);
    let bstyle = tk.type_.badge;
    if let Some(fps) = shell.perf.fps(ui.now) {
        let more = format!("{badge} · {fps} fps");
        if ui.measure(&bstyle, &more).width <= badge_r.w {
            badge = more;
        }
    }
    ui.label(&bstyle, &badge, badge_r, p.text_tertiary, Align::End, Some(bg));

    // Resize grip on the sidebar's right edge.
    let grip = Rect::new(clip.right() - tk.size.resize_grip, tk.size.titlebar, tk.size.resize_grip * 2.0, clip.h - tk.size.titlebar);
    let resp = ui.interact(id("sb.grip"), grip, false);
    if resp.hovered || shell.sidebar_drag.is_some() {
        ui.cursor = CursorKind::ResizeEw;
    }
    if let Some(m) = ui.input.mouse {
        if resp.press_started {
            shell.sidebar_drag = Some((m.x, shell.sidebar_width));
        }
        if let Some((start_x, start_w)) = shell.sidebar_drag {
            if ui.input.down {
                actions.push(Action::SidebarWidth(start_w + m.x - start_x));
            } else {
                shell.sidebar_drag = None;
            }
        }
    }

    ui.restore_clip(prev_clip);
}

fn omnibox_field(ui: &mut Ui, shell: &Shell, field: Rect, actions: &mut Vec<Action>) {
    let tk = ui.theme.tokens;
    let p = *ui.theme.p();
    let resp = ui.interact(id("sb.omnibox"), field, true);
    let fill = ui.theme.interactive_fill(p.bg_surface, resp.hover_t, resp.press_t);
    let palette_here = shell.palette.open && shell.palette.target == Target::CurrentTab;
    ui.panel(field, fill, tk.radius.md, if palette_here { p.border_strong } else { p.border });
    if resp.focused {
        ui.focus_ring(field, tk.radius.md);
    }
    let tab = shell.browser.active_tab();
    let (icon, text) = match tab {
        Some(t) => {
            let icon = match t.security() {
                SecurityState::Secure => Icon::Lock,
                SecurityState::Insecure => Icon::LockOpen,
                SecurityState::Internal => Icon::Shield,
            };
            let text = match t.security() {
                SecurityState::Internal => t.url(),
                _ => oxide_core::host_of(t.url()).trim_start_matches("www."),
            };
            (icon, text)
        }
        None => (Icon::Search, "Search or enter address"),
    };
    let ir = Rect::new(field.x + tk.space.s3, field.y, tk.icon.size, field.h);
    ui.icon(icon, ir, p.text_primary, tk.icon.rest_opacity * 0.85, fill);
    let tr = Rect::new(ir.right() + tk.space.s2, field.y, field.right() - ir.right() - tk.space.s2 - tk.space.s3, field.h);
    let style = tk.type_.url;
    let color = if tab.is_some() { p.text_secondary } else { p.text_tertiary };
    ui.label(&style, text, tr, color, Align::Start, Some(fill));
    if resp.clicked {
        let url = tab.map(|t| t.url().to_string());
        actions.push(Action::OpenPalette(url, Target::CurrentTab));
    }
}

enum Row<'a> {
    Group { id: GroupId, name: &'a str, collapsed: bool, count: usize },
    Tab { tab: &'a Tab, depth: u8, last_in_group: bool },
    NewTab,
}

/// Tree-style tab list. Returns the content height.
fn tab_list(ui: &mut Ui, shell: &Shell, list: Rect, actions: &mut Vec<Action>) -> f32 {
    let tk = ui.theme.tokens;
    let ws = shell.browser.workspace();

    // Flatten tabs into rows, gathering grouped tabs under their header.
    let mut rows: Vec<Row> = Vec::with_capacity(ws.tabs.len() + ws.groups.len() + 1);
    let mut emitted: smallset::Set = smallset::Set::default();
    for t in &ws.tabs {
        match t.group {
            None => rows.push(Row::Tab { tab: t, depth: 0, last_in_group: false }),
            Some(g) if !emitted.contains(g) => {
                emitted.insert(g);
                let Some(group) = ws.groups.iter().find(|x| x.id == g) else {
                    rows.push(Row::Tab { tab: t, depth: 0, last_in_group: false });
                    continue;
                };
                let members: Vec<&Tab> = ws.tabs.iter().filter(|x| x.group == Some(g)).collect();
                rows.push(Row::Group { id: g, name: &group.name, collapsed: group.collapsed, count: members.len() });
                if !group.collapsed {
                    let n = members.len();
                    for (i, m) in members.into_iter().enumerate() {
                        rows.push(Row::Tab { tab: m, depth: 1, last_in_group: i + 1 == n });
                    }
                }
            }
            Some(_) => {}
        }
    }
    rows.push(Row::NewTab);

    let prev = ui.push_clip(list);
    let pad = tk.space.s2;
    let scroll = ui.animate(id("sb.list.scroll"), shell.list_scroll, tk.motion.scroll);
    let mut y = list.y - scroll.round();
    let start = y;
    for row in &rows {
        let h = match row {
            Row::Group { .. } => tk.size.group_header,
            _ => tk.size.tab,
        };
        let rr = Rect::new(list.x + pad, y, list.w - 2.0 * pad, h);
        // Skip work for rows that are scrolled out of view, but keep their height.
        if rr.bottom() >= list.y && rr.y <= list.bottom() {
            match *row {
                Row::Group { id: g, name, collapsed, count } => group_row(ui, g, name, collapsed, count, rr, actions),
                Row::Tab { tab, depth, last_in_group } => tab_row(ui, shell, tab, depth, last_in_group, rr, actions),
                Row::NewTab => new_tab_row(ui, rr, actions),
            }
        }
        y += h + if matches!(row, Row::Group { .. }) { 0.0 } else { 2.0 };
    }
    ui.restore_clip(prev);
    y - start
}

mod smallset {
    use oxide_core::GroupId;
    /// Linear set; a workspace has a handful of groups.
    #[derive(Default)]
    pub struct Set(Vec<GroupId>);
    impl Set {
        pub fn contains(&self, g: GroupId) -> bool {
            self.0.contains(&g)
        }
        pub fn insert(&mut self, g: GroupId) {
            self.0.push(g);
        }
    }
}

fn group_row(ui: &mut Ui, g: GroupId, name: &str, collapsed: bool, count: usize, r: Rect, actions: &mut Vec<Action>) {
    let tk = ui.theme.tokens;
    let p = *ui.theme.p();
    let resp = ui.interact(id(("group", g.0)), r, true);
    let bg = p.bg_sidebar;
    let fill = ui.theme.interactive_fill(bg, 1.0, resp.press_t);
    let under = bg.mix(fill, resp.hover_t);
    ui.fill(r, bg.with_alpha(0.0).mix(fill, resp.hover_t), tk.radius.sm);
    let chev = if collapsed { Icon::ChevronRight } else { Icon::ChevronDown };
    let ir = Rect::new(r.x + tk.space.s1, r.y, tk.icon.size, r.h);
    ui.icon(chev, ir.inset_xy(2.0, 0.0), p.text_primary, tk.icon.rest_opacity * 0.8, under);
    let mut count_buf = [0u8; 8];
    let count_s = fmt_usize(count, &mut count_buf);
    let style = tk.type_.badge;
    let cr = Rect::new(r.right() - tk.space.s8, r.y, tk.space.s8 - tk.space.s2, r.h);
    ui.label(&style, count_s, cr, p.text_tertiary, Align::End, None);
    let tr = Rect::new(ir.right() + tk.space.s2, r.y, cr.x - ir.right() - tk.space.s3, r.h);
    let title = tk.type_.meta;
    ui.label(&title, name, tr, p.text_secondary, Align::Start, Some(under));
    if resp.focused {
        ui.focus_ring(r, tk.radius.sm);
    }
    if resp.clicked {
        actions.push(Action::ToggleGroup(g));
    }
}

fn fmt_usize(n: usize, buf: &mut [u8; 8]) -> &str {
    let mut i = buf.len();
    let mut n = n;
    loop {
        i -= 1;
        buf[i] = b'0' + (n % 10) as u8;
        n /= 10;
        if n == 0 || i == 0 {
            break;
        }
    }
    std::str::from_utf8(&buf[i..]).unwrap_or("")
}

fn tab_row(ui: &mut Ui, shell: &Shell, tab: &Tab, depth: u8, last: bool, r: Rect, actions: &mut Vec<Action>) {
    let tk = ui.theme.tokens;
    let p = *ui.theme.p();
    let indent = depth as f32 * tk.size.tree_indent;
    if depth > 0 {
        // Tree guide.
        let gx = r.x + tk.space.s3;
        let gh = if last { r.h * 0.5 } else { r.h + 2.0 };
        ui.hairline_v(gx, r.y, gh, p.border_strong);
    }
    let r = Rect::new(r.x + indent, r.y, r.w - indent, r.h);
    let ws = shell.browser.workspace();
    let is_active = ws.active == Some(tab.id);
    let in_split = ws.split == Some(tab.id);
    let resp = ui.interact(id(("tab", tab.id)), r, true);
    let bg = p.bg_sidebar;

    let fill = if is_active { p.bg_elevated } else { bg.mix(ui.theme.interactive_fill(bg, 1.0, resp.press_t), resp.hover_t) };
    if is_active || in_split {
        ui.panel(r, fill, tk.radius.md, p.border);
    } else {
        ui.fill(r, fill.with_alpha(resp.hover_t), tk.radius.md);
    }

    let dim = if tab.hibernated { tk.state.dimmed } else { 1.0 };
    let fav = Rect::new(r.x + tk.space.s2, r.y + (r.h - tk.icon.size) * 0.5, tk.icon.size, tk.icon.size);
    favicon(ui, tab.url(), fav, fill, dim);

    // Trailing controls: close (hover/active only) and audio.
    let b = tk.size.icon_button - tk.space.s2;
    let show_close = is_active || resp.hovered || resp.focused;
    let mut right = r.right() - tk.space.s1;
    let close_r = Rect::new(right - b, r.y + (r.h - b) * 0.5, b, b);
    let mut close_clicked = false;
    if show_close {
        let cr = ui.icon_button(id(("tab.close", tab.id)), Icon::X, close_r, fill, true);
        close_clicked = cr.clicked;
        right = close_r.x;
    } else {
        // Keep hover alive when moving from the row onto the button's area.
        let _ = ui.animate(id(("tab.close.vis", tab.id)), 0.0, tk.motion.fast);
    }
    if tab.audible {
        let ar = Rect::new(right - b, r.y + (r.h - b) * 0.5, b, b);
        let icon = if tab.muted { Icon::VolumeOff } else { Icon::Volume };
        if ui.icon_button(id(("tab.mute", tab.id)), icon, ar, fill, true).clicked {
            actions.push(Action::ToggleMute(tab.id));
        }
        right = ar.x;
    }

    let tx = fav.right() + tk.space.s2;
    let tr = Rect::new(tx, r.y, right - tx - tk.space.s1, r.h);
    let color = if tab.hibernated {
        p.text_tertiary
    } else if is_active {
        p.text_primary
    } else {
        p.text_secondary.mix(p.text_primary, resp.hover_t)
    };
    let style = tk.type_.title;
    ui.label(&style, &tab.title, tr, color, Align::Start, Some(fill));

    if resp.focused {
        ui.focus_ring(r, tk.radius.md);
    }
    if close_clicked {
        actions.push(Action::Close(tab.id));
    } else if resp.press_started || (resp.clicked && resp.focused) {
        actions.push(Action::Activate(tab.id));
    }
}

fn new_tab_row(ui: &mut Ui, r: Rect, actions: &mut Vec<Action>) {
    let tk = ui.theme.tokens;
    let p = *ui.theme.p();
    let resp = ui.interact(id("sb.newtab.row"), r, true);
    let bg = p.bg_sidebar;
    let hover = ui.theme.interactive_fill(bg, 1.0, resp.press_t);
    let under = bg.mix(hover, resp.hover_t);
    ui.fill(r, hover.with_alpha(resp.hover_t), tk.radius.md);
    let ir = Rect::new(r.x + tk.space.s2, r.y + (r.h - tk.icon.size) * 0.5, tk.icon.size, tk.icon.size);
    let op = tk.icon.rest_opacity * 0.8 + 0.2 * resp.hover_t;
    ui.icon(Icon::Plus, ir, p.text_primary, op, under);
    let tr = Rect::new(ir.right() + tk.space.s2, r.y, r.w - ir.right() + r.x - tk.space.s4, r.h);
    let style = tk.type_.title;
    ui.label(&style, "New Tab", tr, p.text_tertiary.mix(p.text_secondary, resp.hover_t), Align::Start, None);
    if resp.focused {
        ui.focus_ring(r, tk.radius.md);
    }
    if resp.clicked {
        actions.push(Action::OpenPalette(None, Target::NewTab));
    }
}

// ---------------------------------------------------------------------------------------
// Compact top bar

fn top_bar(ui: &mut Ui, shell: &mut Shell, r: Rect, sb_t: f32, actions: &mut Vec<Action>) {
    let tk = ui.theme.tokens;
    let p = *ui.theme.p();
    let bg = p.bg_sidebar;
    ui.drag_region(r);
    let b = tk.size.icon_button;
    let by = r.y + ((r.h - b) * 0.5).round();

    // Right: caption buttons (Windows/Linux), then page actions.
    let mut right = r.right();
    if !shell.native_traffic_lights {
        let cw = tk.size.caption_button;
        let max_icon = if shell.maximized { Icon::WinRestore } else { Icon::WinMaximize };
        for (key, icon, action, danger) in [
            ("cap.close", Icon::WinClose, WindowAction::Close, true),
            ("cap.max", max_icon, WindowAction::ToggleMaximize, false),
            ("cap.min", Icon::WinMinimize, WindowAction::Minimize, false),
        ] {
            right -= cw;
            let cr = Rect::new(right, r.y, cw, r.h);
            let resp = ui.interact(id(key), cr, false);
            let (hover_bg, fg_hover) = if danger {
                (p.danger.shade(-0.1 * resp.press_t), p.on_danger)
            } else {
                (ui.theme.interactive_fill(bg, 1.5, resp.press_t), p.text_primary)
            };
            let fill = bg.mix(hover_bg, resp.hover_t);
            ui.fill(cr, hover_bg.with_alpha(resp.hover_t), 0.0);
            let fg = p.text_primary.mix(fg_hover, resp.hover_t);
            ui.icon(icon, cr, fg, 0.9, fill);
            if resp.clicked {
                actions.push(Action::Window(action));
            }
        }
        right -= tk.space.s2;
    } else {
        right -= tk.space.s2;
    }

    let has_tab = shell.browser.active_tab().is_some();
    let split_on = shell.browser.workspace().split.is_some();
    let bookmarked = shell.is_bookmarked();
    let (shield, shield_on) = (shell.shield.filters.is_some(), crate::shield::is_on(shell));
    for (key, icon, action, on) in [
        ("top.more", Icon::More, Action::OpenPalette(None, Target::NewTab), false),
        ("top.split", Icon::Columns, Action::Run(Command::ToggleSplit), split_on),
        ("top.star", Icon::Star, Action::ToggleBookmark, bookmarked),
    ] {
        right -= b;
        let br = Rect::new(right, by, b, b);
        if on {
            ui.fill(br, p.bg_surface, tk.radius.sm);
        }
        if ui.icon_button(id(key), icon, br, if on { p.bg_surface } else { bg }, has_tab || key == "top.more").clicked {
            actions.push(action);
        }
        right -= tk.space.s1;
    }
    if shield {
        right -= b;
        let br = Rect::new(right, by, b, b);
        shell.shield_button = br;
        if ui.icon_button(id("top.shield"), Icon::Shield, br, bg, true).clicked {
            actions.push(Action::Run(Command::AdBlocker));
        }
        // Struck through where it is off.
        if !shield_on {
            let c = br.center();
            for i in 0..16 {
                let d = i as f32 - 7.5;
                ui.fill(Rect::new(c.x + d - 0.75, c.y + d - 0.75, 1.5, 1.5), p.text_primary, 0.5);
            }
        }
        right -= tk.space.s1;
    }

    // Left: page identity, or full navigation when the sidebar is collapsed.
    let mut x = r.x + tk.space.s2;
    if sb_t < 0.5 {
        if shell.native_traffic_lights {
            x += 76.0;
        }
        let tab = shell.browser.active_tab();
        let (can_back, can_fwd) = tab.map_or((false, false), |t| (t.can_go_back(), t.can_go_forward()));
        for (key, icon, action, enabled) in [
            ("top.toggle", Icon::PanelLeft, Command::ToggleSidebar, true),
            ("top.back", Icon::ArrowLeft, Command::Back, can_back),
            ("top.fwd", Icon::ArrowRight, Command::Forward, can_fwd),
            ("top.reload", Icon::RotateCw, Command::Reload, tab.is_some()),
        ] {
            if ui.icon_button(id(key), icon, Rect::new(x, by, b, b), bg, enabled).clicked {
                actions.push(Action::Run(action));
            }
            x += b + tk.space.s1;
        }
        x += tk.space.s2;
        let fw = (right - x - tk.space.s4).clamp(0.0, 480.0);
        let field = Rect::new(x, r.y + ((r.h - tk.size.icon_button) * 0.5).round(), fw, tk.size.icon_button);
        omnibox_field(ui, shell, field, actions);
    } else if let Some(tab) = shell.browser.active_tab() {
        x += tk.space.s1;
        let style = tk.type_.title;
        let avail = (right - x - tk.space.s4).max(0.0);
        let title_w = ui.measure(&style, &tab.title).width.min(avail * 0.6);
        let tr = Rect::new(x, r.y, title_w, r.h);
        ui.label(&style, &tab.title, tr, p.text_primary, Align::Start, Some(bg));
        let ux = tr.right() + tk.space.s3;
        let url_style = tk.type_.url;
        let ur = Rect::new(ux, r.y, (right - ux - tk.space.s4).max(0.0), r.h);
        ui.label(&url_style, tab.url(), ur, p.text_tertiary, Align::Start, Some(bg));
    }
}

// ---------------------------------------------------------------------------------------
// Viewport

fn viewport(ui: &mut Ui, shell: &mut Shell, area: Rect, radius: f32, framed: f32, actions: &mut Vec<Action>) {
    let tk = ui.theme.tokens;
    let p = *ui.theme.p();
    let ws = shell.browser.workspace();
    let (Some(active), split) = (ws.active, ws.split) else {
        ui.fill(area, p.bg_canvas, radius);
        return;
    };
    let split_t = ui.animate(id("split"), if split.is_some() { 1.0 } else { 0.0 }, tk.motion.slow);
    let panes: smallvec_2::Panes = match split {
        Some(other) => {
            let gap = tk.space.s1;
            let w0 = ((area.w - gap) * (1.0 - 0.5 * split_t)).round();
            smallvec_2::Panes::two(
                (active, Rect::new(area.x, area.y, w0, area.h)),
                (other, Rect::new(area.x + w0 + gap, area.y, area.w - w0 - gap, area.h)),
            )
        }
        None => smallvec_2::Panes::one((active, area)),
    };
    let is_split = split.is_some();
    for &(tab_id, frame) in panes.iter() {
        if frame.w < 1.0 {
            continue;
        }
        let focused = tab_id == active;
        let border = if is_split && focused { p.accent.fade(0.6) } else { p.border.fade(framed.max(if is_split { 1.0 } else { 0.0 })) };
        ui.quad(Quad::rect(frame, p.bg_canvas).radius(radius).border(tk.size.hairline, border));
        if framed < 0.99 && !is_split {
            ui.hairline_h(frame.x, frame.y, frame.w, p.border.fade(1.0 - framed));
        }
        // Clicking into the other split pane focuses it.
        if is_split && !focused {
            let resp = ui.interact(id(("pane", tab_id)), frame, false);
            if resp.press_started {
                actions.push(Action::Activate(tab_id));
            }
        }
        let Some(tab) = shell.browser.tab(tab_id).cloned() else { continue };
        let inner = frame.inset(tk.size.hairline);
        let prev = ui.push_clip(inner);
        pages::draw(ui, shell, &tab, inner, radius, actions);
        ui.restore_clip(prev);
    }
}

mod smallvec_2 {
    use oxide_core::TabId;
    use oxide_gfx::Rect;
    /// At most two panes; avoids a heap allocation per frame.
    pub struct Panes {
        items: [(TabId, Rect); 2],
        len: usize,
    }
    impl Panes {
        pub fn one(a: (TabId, Rect)) -> Self {
            Panes { items: [a, a], len: 1 }
        }
        pub fn two(a: (TabId, Rect), b: (TabId, Rect)) -> Self {
            Panes { items: [a, b], len: 2 }
        }
        pub fn iter(&self) -> impl Iterator<Item = &(TabId, Rect)> {
            self.items[..self.len].iter()
        }
    }
}

// ---------------------------------------------------------------------------------------
// Command palette

pub fn palette_visible_rows(h: f32, tk: &crate::tokens::DesignTokens) -> usize {
    let avail = h * (1.0 - tk.size.palette_top) - tk.size.palette_input - tk.space.s12 * 2.0;
    ((avail / tk.size.palette_row).floor() as usize).clamp(3, tk.size.palette_max_rows)
}

fn palette(ui: &mut Ui, shell: &mut Shell, w: f32, h: f32, actions: &mut Vec<Action>) {
    let tk = ui.theme.tokens;
    let p = *ui.theme.p();
    let t = ui.animate(id("palette"), if shell.palette.open { 1.0 } else { 0.0 }, tk.motion.base);
    if t <= 0.001 {
        return;
    }
    shell.palette.refresh(&shell.browser);
    let pal = &shell.palette;

    // Scrim: dims the window and closes the palette on click.
    let full = Rect::new(0.0, 0.0, w, h);
    ui.fill(full, p.scrim.fade(t), 0.0);
    let scrim = ui.block(id("palette.scrim"), full);
    if scrim.clicked && pal.open {
        actions.push(Action::ClosePalette);
    }

    let rows_visible = palette_visible_rows(h, &tk).min(pal.items.len());
    let list_h = if rows_visible > 0 { tk.size.hairline + tk.space.s2 * 2.0 + rows_visible as f32 * tk.size.palette_row } else { 0.0 };
    let footer_h = tk.space.s8;
    let pw = tk.size.palette_width.min(w - tk.space.s12);
    let ph = tk.size.palette_input + list_h + footer_h;
    let px = ((w - pw) * 0.5).round();
    let py = (h * tk.size.palette_top).round() - (1.0 - t) * tk.space.s2;
    let panel = Rect::new(px, py, pw, ph).scale_center(0.98 + 0.02 * t);

    // The only shadows in the UI: floating overlays.
    ui.quad(Quad::shadow(panel.translate(0.0, 16.0), tk.radius.lg, 32.0, p.shadow.fade(t)));
    ui.quad(Quad::shadow(panel.translate(0.0, 1.0), tk.radius.lg, 2.0, p.shadow.fade(0.5 * t)));
    let bg = p.bg_elevated;
    ui.quad(Quad::rect(panel, bg.fade(t)).radius(tk.radius.lg).border(tk.size.hairline, p.border_strong.fade(t)));
    ui.block(id("palette.panel"), panel);
    let prev = ui.push_clip(panel);

    // Input row.
    let input = Rect::new(panel.x, panel.y, panel.w, tk.size.palette_input);
    let ir = Rect::new(input.x + tk.space.s4, input.y, tk.icon.size, input.h);
    ui.icon(Icon::Search, ir, p.text_primary, tk.icon.rest_opacity, bg);
    let tx = ir.right() + tk.space.s3;
    let text_r = Rect::new(tx, input.y, input.right() - tx - tk.space.s4, input.h);
    let style = tk.type_.input;
    if ui.input.mouse.is_some_and(|m| text_r.contains(m)) {
        ui.cursor = CursorKind::Text;
    }
    let placeholder = match pal.target {
        Target::CurrentTab => "Search or enter address",
        Target::NewTab => "Search tabs, history, commands — or enter an address",
    };
    if pal.query.is_empty() {
        ui.label(&style, placeholder, text_r, p.text_tertiary.fade(t), Align::Start, Some(bg));
    } else {
        let m = ui.measure(&style, &pal.query);
        let ty = text_r.y + ((text_r.h - style.line_height) * 0.5).round();
        if pal.selected_all {
            let sel = Rect::new(text_r.x - 2.0, ty, m.width.min(text_r.w) + 4.0, style.line_height);
            ui.fill(sel, p.accent.fade(0.28 * t), tk.radius.xs * 0.5);
        }
        // Keep the caret end visible for long input.
        let x = if m.width > text_r.w { text_r.right() - m.width - 2.0 } else { text_r.x };
        let prev_t = ui.push_clip(text_r.inset_xy(0.0, 0.0));
        ui.text_at(&style, &pal.query, x, ty, p.text_primary.fade(t));
        ui.restore_clip(prev_t);
    }
    // Caret, blinking from the moment the palette opened.
    let since = ui.now.saturating_duration_since(pal.opened_at).as_secs_f32();
    let blink_on = ((since / tk.motion.caret_blink) as u32).is_multiple_of(2);
    if pal.open && blink_on && !pal.selected_all {
        let qw = if pal.query.is_empty() { 0.0 } else { ui.measure(&style, &pal.query).width.min(text_r.w - 2.0) };
        let cy = text_r.y + ((text_r.h - style.line_height) * 0.5).round();
        ui.fill(Rect::new(text_r.x + qw + 1.0, cy + 1.0, 1.5, style.line_height - 2.0), p.text_primary.fade(t), 0.0);
    }

    // Results.
    if rows_visible > 0 {
        ui.hairline_h(panel.x, input.bottom(), panel.w, p.border.fade(t));
        let mut y = input.bottom() + tk.size.hairline + tk.space.s2;
        let start = pal.scroll.min(pal.items.len().saturating_sub(rows_visible));
        let selected = pal.selected;
        let mut hovered_row = None;
        for (i, item) in pal.items.iter().enumerate().skip(start).take(rows_visible) {
            let rr = Rect::new(panel.x + tk.space.s2, y, panel.w - tk.space.s4, tk.size.palette_row);
            let resp = ui.interact(id(("palette.row", i)), rr, false);
            if resp.hovered && ui.input.mouse_moved {
                hovered_row = Some(i);
            }
            let is_sel = i == selected;
            let sel_fill = ui.theme.interactive_fill(bg, 1.5, resp.press_t);
            let row_bg = if is_sel { sel_fill } else { bg };
            if is_sel {
                ui.fill(rr, sel_fill.fade(t), tk.radius.md);
            }
            let icon_r = Rect::new(rr.x + tk.space.s3, rr.y, tk.icon.size, rr.h);
            let op = if is_sel { tk.icon.hover_opacity } else { tk.icon.rest_opacity };
            ui.icon(item.icon, icon_r, p.text_primary, op * t, row_bg);

            // Right side: shortcut keycaps, or the enter hint on the selected row.
            let mut right = rr.right() - tk.space.s3;
            if is_sel {
                let er = Rect::new(right - tk.icon.size, rr.y, tk.icon.size, rr.h);
                ui.icon(Icon::CornerDownLeft, er, p.text_primary, tk.icon.rest_opacity * t, row_bg);
                right = er.x - tk.space.s2;
            }
            let kind_style = tk.type_.meta;
            let kw = ui.measure(&kind_style, item.kind).width;
            let kr = Rect::new(right - kw, rr.y, kw, rr.h);
            ui.label(&kind_style, item.kind, kr, p.text_tertiary.fade(t), Align::End, None);
            right = kr.x - tk.space.s4;

            let tx = icon_r.right() + tk.space.s3;
            let title_style = tk.type_.title;
            let avail = (right - tx).max(0.0);
            let tw = ui.measure(&title_style, &item.title).width.min(avail * 0.62);
            let tr = Rect::new(tx, rr.y, tw, rr.h);
            ui.label(&title_style, &item.title, tr, p.text_primary.fade(t), Align::Start, Some(row_bg));
            if !item.detail.is_empty() {
                let ds = if item.detail_is_url { tk.type_.url } else { tk.type_.badge };
                let dx = tr.right() + tk.space.s2;
                let dr = Rect::new(dx, rr.y, (right - dx).max(0.0), rr.h);
                ui.label(&ds, &item.detail, dr, p.text_tertiary.fade(t), Align::Start, Some(row_bg));
            }
            if resp.clicked {
                actions.push(Action::Palette(item.action.clone()));
            }
            y += tk.size.palette_row;
        }
        if let Some(i) = hovered_row {
            shell.palette.selected = i;
        }
    }

    // Footer hints.
    let pal = &shell.palette;
    let fr = Rect::new(panel.x, panel.bottom() - footer_h, panel.w, footer_h);
    ui.hairline_h(panel.x, fr.y, panel.w, p.border.fade(t));
    let hint_style = tk.type_.badge;
    let mut x = fr.x + tk.space.s4;
    let target_label = match pal.target {
        Target::CurrentTab => "Opens in this tab",
        Target::NewTab => "Opens in a new tab",
    };
    for (key, what) in [("↑↓", "navigate"), ("↵", "open"), ("esc", "close")] {
        let kw = ui.measure(&hint_style, key).width + tk.space.s2;
        let kr = Rect::new(x, fr.y + (fr.h - tk.space.s5) * 0.5, kw, tk.space.s5);
        ui.panel(kr, p.bg_surface.fade(t), tk.radius.xs, p.border.fade(t));
        ui.label(&hint_style, key, kr, p.text_secondary.fade(t), Align::Center, None);
        x = kr.right() + tk.space.s2;
        let meta = tk.type_.meta;
        let ww = ui.measure(&meta, what).width;
        ui.label(&meta, what, Rect::new(x, fr.y, ww, fr.h), p.text_tertiary.fade(t), Align::Start, None);
        x += ww + tk.space.s4;
    }
    let meta = tk.type_.meta;
    let tw = ui.measure(&meta, target_label).width;
    let tr = Rect::new(fr.right() - tk.space.s4 - tw, fr.y, tw, fr.h);
    if tr.x > x {
        ui.label(&meta, target_label, tr, p.text_tertiary.fade(t), Align::End, None);
    }
    ui.restore_clip(prev);
}
