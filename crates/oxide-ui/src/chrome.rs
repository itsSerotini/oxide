//! The browser chrome: sidebar, compact top bar, framed viewport and command palette.
//! Pure layout + paint; every state change is emitted as an [`Action`].

use oxide_core::{GroupId, SecurityState, Tab, TabGroup, title_for_url};
use oxide_gfx::{Color, Quad, Rect};

use crate::arrange::{self, Do, Dragged, Item, Of};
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
    let open = shell.sidebar_open() && !shell.zen;
    let sb_t = ui.animate(id("sidebar"), if open { 1.0 } else { 0.0 }, slow);
    let at = match shell.settings.get("layout.tabs") {
        "top" => TabsAt::Top,
        "right" => TabsAt::Right,
        _ => TabsAt::Left,
    };
    let side_w = if at == TabsAt::Top { 0.0 } else { (sidebar_width(shell) * sb_t).round() };
    let strip_h = if at == TabsAt::Top { (tk.size.titlebar * sb_t).round() } else { 0.0 };
    let bar_h = (tk.size.titlebar * (1.0 - zen_t)).round();
    let top_h = strip_h + bar_h;
    let marks_h = crate::library::bar::height(ui, shell);
    let framed = sb_t * (1.0 - zen_t);
    let inset = (tk.size.viewport_inset * framed).round();
    let radius = tk.radius.md * framed;

    ui.set_layer(LAYER_BASE);
    shell.shield_button = Rect::default();
    shell.tip = None;
    shell.arrange.places = Default::default();

    // Viewport frame(s), with DevTools docked underneath when open.
    // Pages record where they're drawn as they paint (select popups anchor to them).
    shell.drawn = std::mem::take(&mut shell.views);
    shell.panes.clear();
    // The frame has a margin on the sides where no sidebar is.
    let (left, right) = match at {
        TabsAt::Left => (side_w, inset),
        TabsAt::Right => (inset, side_w),
        TabsAt::Top => (inset, inset),
    };
    let area = Rect::new(left, top_h + marks_h, w - left - right, h - top_h - marks_h - inset);
    if marks_h > 0.5 {
        let end = if at == TabsAt::Right { side_w } else { 0.0 };
        let from = if at == TabsAt::Left { side_w } else { 0.0 };
        crate::library::bar::draw(ui, shell, Rect::new(from, top_h, w - from - end, marks_h), actions);
    }
    crate::devtools::begin_frame(shell);
    let dock_t = ui.animate(id("devtools"), if shell.devtools.open { 1.0 } else { 0.0 }, tk.motion.base);
    let (page_area, dock) = crate::devtools::split(&shell.devtools, area, dock_t, tk.space.s1);
    if let Some(dock) = dock {
        crate::devtools::draw(ui, shell, dock, tk.radius.md * framed.max(0.5), actions);
    }
    // (Pages hear nothing from the moment on that something of the window's own opens.)
    let covered = std::mem::replace(&mut ui.covered, shell.arrange.is_open());
    viewport(ui, shell, page_area, radius, framed, actions);
    ui.covered = covered;
    shell.focus_search = false;

    if bar_h > 0.5 {
        let x = if at == TabsAt::Left { side_w } else { 0.0 };
        let bar = Rect::new(x, top_h - tk.size.titlebar, w - x, tk.size.titlebar);
        top_bar(ui, shell, bar, at, sb_t, actions);
    }
    if strip_h > 0.5 {
        tab_strip(ui, shell, Rect::new(0.0, strip_h - tk.size.titlebar, w, tk.size.titlebar), actions);
    }
    match at {
        TabsAt::Left if side_w > 0.5 => sidebar(ui, shell, Rect::new(0.0, 0.0, side_w, h), at, actions),
        TabsAt::Right if side_w > 0.5 => sidebar(ui, shell, Rect::new(w - side_w, top_h, side_w, h - top_h), at, actions),
        _ => {}
    }
    if top_h > 0.5 {
        caption_buttons(ui, shell, Rect::new(0.0, top_h.min(tk.size.titlebar) - tk.size.titlebar, w, tk.size.titlebar), actions);
    }

    ui.set_layer(LAYER_OVERLAY);
    shell.over.clear();
    let asking = shell.browser.active_tab().is_some_and(|t| shell.questions.of(t.id, t.nav).is_some());
    if !asking && !crate::passwords::draw::save(ui, shell, page_area, actions) {
        crate::popups::draw(ui, shell, page_area, actions);
    }
    crate::find::draw(ui, shell);
    zoom_note(ui, shell, page_area);
    // (Text is over all else of its layer: what covers it needs one of its own.)
    ui.set_layer(LAYER_OVERLAY + 1);
    crate::downloads::draw(ui, shell, w, h, actions);
    crate::shield::draw(ui, shell, w, h, actions);
    crate::updates::draw(ui, shell, w, h, actions);
    crate::passwords::draw::list(ui, shell, w, h, actions);
    crate::select_popup::draw(ui, shell, w, h, actions);
    crate::pickers::draw(ui, shell, w, h, actions);
    crate::complaint::draw(ui, shell, w, h);
    crate::page_menu::draw(ui, shell, w, h, actions);
    crate::library::bar::draw_menu(ui, shell, w, h, actions);
    ui.set_layer(LAYER_OVERLAY + 2);
    palette(ui, shell, w, h, actions);
    arrange::draw(ui, shell, w, h, actions);
    crate::clear_data::draw(ui, shell, w, h, actions);
    tip(ui, shell, w, h);
    // A question is over everything and takes the clicks: nothing a page can open may lie
    // over it while the time runs until its buttons work.
    ui.set_layer(LAYER_OVERLAY + 4);
    crate::questions::draw(ui, shell, page_area, actions);
    ui.set_layer(LAYER_BASE);
}

/// Where the list of tabs is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TabsAt {
    Left,
    Right,
    Top,
}

fn sidebar_width(shell: &Shell) -> f32 {
    shell.settings.number("layout.side-width")
}

/// How wide the window's own buttons are.
fn captions_width(shell: &Shell, tk: &crate::tokens::DesignTokens) -> f32 {
    if shell.native_traffic_lights { 0.0 } else { 3.0 * tk.size.caption_button }
}

/// What the button under the pointer is for, once it stays there.
fn tip(ui: &mut Ui, shell: &mut Shell, w: f32, h: f32) {
    const WAIT: f32 = 0.6;
    let Some((title, command, at)) = shell.tip.take().filter(|_| !ui.input.down && !shell.palette.open) else {
        shell.tip_since = None;
        return;
    };
    if shell.tip_since.as_ref().is_none_or(|(t, _)| *t != title) {
        shell.tip_since = Some((title.clone(), ui.now));
    }
    let since = shell.tip_since.as_ref().map_or(0.0, |(_, t)| ui.now.saturating_duration_since(*t).as_secs_f32());
    if since < WAIT {
        ui.animate_at(Some(ui.clock + f64::from(WAIT - since) + 0.01));
        return;
    }
    let tk = ui.theme.tokens;
    let p = *ui.theme.p();
    let keys = command.map(|c| crate::settings::keys::shown(&shell.settings, c)).unwrap_or_default();
    let (style, badge) = (tk.type_.meta, tk.type_.badge);
    let tw = ui.measure(&style, &title).width.ceil();
    let kw = if keys.is_empty() { 0.0 } else { ui.measure(&badge, &keys).width.ceil() + tk.space.s2 };
    let (tip_w, tip_h) = (tw + kw + 2.0 * tk.space.s2, style.line_height + tk.space.s2);
    let x = (at.center().x - tip_w * 0.5).clamp(tk.space.s1, (w - tip_w - tk.space.s1).max(tk.space.s1)).round();
    let y = if at.bottom() + tk.space.s1 + tip_h < h { at.bottom() + tk.space.s1 } else { at.y - tk.space.s1 - tip_h };
    let r = Rect::new(x, y, tip_w, tip_h);
    ui.quad(Quad::shadow(r.translate(0.0, 2.0), tk.radius.sm, 8.0, p.shadow));
    ui.panel(r, p.bg_elevated, tk.radius.sm, p.border_strong);
    let inner = r.inset_xy(tk.space.s2, 0.0);
    ui.label(&style, &title, inner, p.text_primary, Align::Start, None);
    ui.label(&badge, &keys, inner, p.text_tertiary, Align::End, None);
}

/// Says what became of something the user asked for.
fn said_note(ui: &mut Ui, shell: &mut Shell, area: Rect) {
    const SHOWN: f32 = 6.0;
    let Some((text, since)) = &shell.said else { return };
    let gone = ui.now.saturating_duration_since(*since).as_secs_f32();
    if gone >= SHOWN {
        shell.said = None;
        return;
    }
    ui.animate_at(Some(ui.clock + f64::from(SHOWN - gone) + 0.01));
    let tk = ui.theme.tokens;
    let p = *ui.theme.p();
    let style = tk.type_.body;
    let w = (ui.measure(&style, text).width.ceil() + 2.0 * tk.space.s4).min(area.w - 2.0 * tk.space.s4).max(0.0);
    let r = Rect::new(area.right() - tk.space.s4 - w, area.y + tk.space.s4, w, tk.space.s8);
    ui.quad(Quad::shadow(r.translate(0.0, 2.0), tk.radius.md, 8.0, p.shadow));
    ui.panel(r, p.bg_elevated, tk.radius.md, p.border_strong);
    ui.label(&style, text, r.inset_xy(tk.space.s4, 0.0), p.text_primary, Align::Start, Some(p.bg_elevated));
}

/// Says how large a page is shown, after the user changed that.
fn zoom_note(ui: &mut Ui, shell: &mut Shell, area: Rect) {
    said_note(ui, shell, area);
    const SHOWN: f32 = 1.5;
    let Some(since) = shell.zoomed else { return };
    let gone = ui.now.saturating_duration_since(since).as_secs_f32();
    let Some(tab) = shell.browser.active_tab().map(|t| t.id).filter(|_| gone < SHOWN) else {
        shell.zoomed = None;
        return;
    };
    ui.animate_at(Some(ui.clock + f64::from(SHOWN - gone) + 0.01));
    let tk = ui.theme.tokens;
    let p = *ui.theme.p();
    let text = format!("{:.0} %", shell.zoom_of(tab) * 100.0);
    let r = Rect::new(area.right() - tk.space.s4 - 64.0, area.y + tk.space.s4, 64.0, tk.space.s8);
    ui.quad(Quad::shadow(r.translate(0.0, 2.0), tk.radius.md, 8.0, p.shadow));
    ui.panel(r, p.bg_elevated, tk.radius.md, p.border_strong);
    ui.label(&tk.type_.title, &text, r, p.text_primary, Align::Center, None);
}

// ---------------------------------------------------------------------------------------
// Favicons

pub fn favicon(ui: &mut Ui, url: &str, r: Rect, bg: Color, opacity: f32) {
    let p = *ui.theme.p();
    // Oxide's own pages wear the brand mark; the design-system page keeps its icon.
    if matches!(url, "oxide://newtab" | "oxide://about") {
        crate::brand::draw(ui, crate::brand::Brand::mark_for(r.w), r, opacity);
        return;
    }
    let internal = match url {
        "oxide://tokens" => Some(Icon::Layers),
        "oxide://blank" => Some(Icon::Globe),
        u if u.starts_with("oxide://settings") => Some(Icon::Settings),
        "oxide://history" => Some(Icon::History),
        "oxide://bookmarks" => Some(Icon::Bookmark),
        "oxide://passwords" => Some(Icon::Key),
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

fn sidebar(ui: &mut Ui, shell: &mut Shell, clip: Rect, at: TabsAt, actions: &mut Vec<Action>) {
    let tk = ui.theme.tokens;
    let p = *ui.theme.p();
    let full = sidebar_width(shell);
    let pad = tk.space.s2;
    // Slide rather than squash while collapsing.
    let r = Rect::new(if at == TabsAt::Left { clip.right() - full } else { clip.x }, clip.y, full, clip.h);
    let prev_clip = ui.push_clip(clip);
    let bg = p.bg_sidebar;
    let b = tk.size.icon_button;
    let mut y = r.y;

    if shell.settings.get("layout.address") == "side" {
        // Row 1: window drag strip with the buttons beside the address.
        let row = Rect::new(r.x + pad, y, full - 2.0 * pad, tk.size.titlebar);
        ui.drag_region(Rect::new(r.x, y, full, tk.size.titlebar));
        let by = row.y + ((row.h - b) * 0.5).round();
        let mut x = row.x + if shell.native_traffic_lights && at == TabsAt::Left { 76.0 } else { 0.0 };
        let mut buttons = crate::layout::at(&shell.settings, "layout.nav");
        if buttons.first() == Some(&"sidebar") {
            crate::layout::draw(ui, shell, "layout.nav", buttons.remove(0), Rect::new(x, by, b, b), bg, actions);
            x += b + tk.space.s1;
        }
        let step = b + tk.space.s1;
        crate::layout::fit(&mut buttons, ((row.right() - x + tk.space.s1) / step).max(0.0) as usize);
        x = row.right() + tk.space.s1 - buttons.len() as f32 * step;
        for name in buttons {
            crate::layout::draw(ui, shell, "layout.nav", name, Rect::new(x, by, b, b), bg, actions);
            x += step;
        }
        y += tk.size.titlebar;

        // Omnibox field.
        let field = Rect::new(r.x + pad, y, full - 2.0 * pad, tk.size.omnibox);
        omnibox_field(ui, shell, field, actions);
        y += tk.size.omnibox + tk.space.s3;
    } else if shell.native_traffic_lights && at == TabsAt::Left {
        ui.drag_region(Rect::new(r.x, y, full, tk.size.titlebar));
        y += tk.size.titlebar;
    } else {
        y += pad;
    }

    // Essentials, in as many rows as they need.
    let gap = tk.space.s2;
    let room = full - 2.0 * pad;
    let n = if shell.settings.bool("layout.pinned") { shell.browser.essentials.len() } else { 0 };
    let cols = n.clamp(1, (((room + gap) / (tk.space.s10 + gap)) as usize).max(1));
    let tile_w = ((room - gap * (cols as f32 - 1.0)) / cols as f32).floor();
    let top = y;
    let mut items: Vec<(Rect, Item)> = Vec::new();
    for (i, t) in shell.browser.essentials.iter().take(n).enumerate() {
        let (row, col) = ((i / cols) as f32, (i % cols) as f32);
        let tr = Rect::new(r.x + pad + col * (tile_w + gap), y + row * (tk.size.essential + gap), tile_w, tk.size.essential);
        items.push((tr, Item::Pin(t.id)));
        pin_tile(ui, shell, t, tr, false, actions);
    }
    if n > 0 {
        y += n.div_ceil(cols) as f32 * (tk.size.essential + gap) + tk.space.s2;
    }

    // Workspace header.
    let header = Rect::new(r.x + pad, y, full - 2.0 * pad, tk.size.group_header);
    let name = shell.browser.workspace().name.to_uppercase();
    let label_r = Rect::new(header.x + tk.space.s2, header.y, header.w - b - tk.space.s2 - tk.space.s1, header.h);
    let label = tk.type_.label;
    let head = Rect::new(header.x, header.y, header.w - b - tk.space.s1, header.h);
    let of = Of::Workspace(shell.browser.active_workspace);
    let resp = ui.interact(id("sb.workspace"), head, true);
    let fill = ui.theme.interactive_fill(bg, 1.0, resp.press_t);
    ui.fill(head, bg.with_alpha(0.0).mix(fill, resp.hover_t), tk.radius.sm);
    ui.label(&label, &name, label_r, p.text_tertiary, Align::Start, Some(bg.mix(fill, resp.hover_t)));
    if resp.focused {
        ui.focus_ring(head, tk.radius.sm);
    }
    if resp.clicked {
        actions.push(Action::Arrange(Do::Menu(of, None)));
    }
    arrange::wants_menu(ui, &resp, of, head, actions);
    // (Without pinned tabs, they are pinned where the first ones would be: above the list.)
    let pins = match n {
        0 => Rect::new(r.x, header.y - tk.space.s1, full, header.h + tk.space.s1),
        _ => Rect::new(r.x, top - tk.space.s1, full, header.y - top),
    };
    let plus = Rect::new(header.right() - b, header.y, b, header.h);
    if ui.icon_button(id("sb.newtab"), Icon::Plus, plus, bg, true).clicked {
        actions.push(Action::Run(Command::NewTab));
    }
    y += tk.size.group_header + tk.space.s1;

    // Tab list (scrollable).
    let footer_h = tk.size.sidebar_footer;
    let list = Rect::new(r.x, y, full, (r.bottom() - footer_h - y).max(0.0));
    let (content_h, front) = tab_list(ui, shell, list, &mut items, actions);
    keep_in_view(ui, shell, front, list.h);
    let places = &mut shell.arrange.places;
    (places.ends, places.max_scroll) = ((list.y, list.bottom()), (content_h - list.h).max(0.0));
    (places.items, places.header, places.list) = (items, head, Rect::new(list.x, header.y, list.w, list.bottom() - header.y));
    if shell.settings.bool("layout.pinned") {
        places.pins = pins;
    }
    let max_scroll = (content_h - list.h).max(0.0);
    if ui.input.mouse.is_some_and(|m| list.contains(m)) && ui.input.scroll != 0.0 && !shell.arrange.is_open() {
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
    let ws_end = workspace_dots(ui, shell, foot.x, fy, foot.w * 0.5, bg, actions);
    let step = b + tk.space.s1;
    let mut buttons = crate::layout::at(&shell.settings, "layout.foot");
    crate::layout::fit(&mut buttons, ((foot.right() - ws_end + tk.space.s1) / step).max(0.0) as usize);
    let x = foot.right() + tk.space.s1 - buttons.len() as f32 * step;
    for (i, name) in buttons.into_iter().enumerate() {
        crate::layout::draw(ui, shell, "layout.foot", name, Rect::new(x + i as f32 * step, fy, b, b), bg, actions);
    }
    // Frame-time badge: CPU cost of the last frame, plus FPS while animating.
    let shown = shell.settings.bool("layout.frame-time");
    let mut badge = if shown { format!("{:.1} ms", shell.perf.build_ms + shell.perf.encode_ms) } else { String::new() };
    let badge_r = Rect::new(ws_end + tk.space.s1, foot.y, x - ws_end - tk.space.s2, foot.h);
    let bstyle = tk.type_.badge;
    if let Some(fps) = shell.perf.fps(ui.now).filter(|_| shown) {
        let more = format!("{badge} · {fps} fps");
        if ui.measure(&bstyle, &more).width <= badge_r.w {
            badge = more;
        }
    }
    ui.label(&bstyle, &badge, badge_r, p.text_tertiary, Align::End, Some(bg));

    // Resize grip on the edge beside the page.
    let edge = if at == TabsAt::Left { clip.right() - tk.size.resize_grip } else { clip.x - tk.size.resize_grip };
    let grip = Rect::new(edge, clip.y + tk.size.titlebar, tk.size.resize_grip * 2.0, clip.h - tk.size.titlebar);
    let resp = ui.interact(id("sb.grip"), grip, false);
    if resp.hovered || shell.sidebar_drag.is_some() {
        ui.cursor = CursorKind::ResizeEw;
    }
    if let Some(m) = ui.input.mouse {
        if resp.press_started {
            shell.sidebar_drag = Some((m.x, full));
        }
        if let Some((start_x, start_w)) = shell.sidebar_drag {
            if ui.input.down {
                let by = if at == TabsAt::Left { m.x - start_x } else { start_x - m.x };
                actions.push(Action::SidebarWidth(start_w + by));
            } else {
                shell.sidebar_drag = None;
            }
        }
    }

    ui.restore_clip(prev_clip);
}

/// The dots that switch workspaces: three, or as many as go into `room`, around the one that
/// is shown. (The menu of each has all.) Returns where they end.
fn workspace_dots(ui: &mut Ui, shell: &mut Shell, x: f32, y: f32, room: f32, bg: Color, actions: &mut Vec<Action>) -> f32 {
    let tk = ui.theme.tokens;
    let p = *ui.theme.p();
    let b = tk.size.icon_button;
    let n = if shell.settings.bool("layout.workspaces") { shell.browser.workspaces.len() } else { 0 };
    let most = ((room / (b + tk.space.s1)) as usize).max(3).min(n);
    let first = shell.browser.active_workspace.saturating_sub(most / 2).min(n - most);
    for i in first..first + most {
        let br = Rect::new(x + (i - first) as f32 * (b + tk.space.s1), y, b, b);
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
        if resp.hovered || resp.focused {
            shell.tip = Some((shell.browser.workspaces[i].name.clone(), Some(Command::SwitchWorkspace(i)), br));
        }
        arrange::wants_menu(ui, &resp, Of::Workspace(i), br, actions);
        shell.arrange.places.items.push((br, Item::Dot(i)));
    }
    x + most as f32 * (b + tk.space.s1)
}

/// A pinned tab: only its picture, in the sidebar or (`flat`) among the tabs along the top.
fn pin_tile(ui: &mut Ui, shell: &Shell, t: &Tab, r: Rect, flat: bool, actions: &mut Vec<Action>) {
    let tk = ui.theme.tokens;
    let p = *ui.theme.p();
    let resp = ui.interact(id(("ess", t.id)), r, true);
    let is_active = shell.browser.workspace().active == Some(t.id);
    let (fill, shape) = if flat {
        let bg = p.bg_sidebar;
        let fill = if is_active { p.bg_elevated } else { bg.mix(ui.theme.interactive_fill(bg, 1.0, resp.press_t), resp.hover_t) };
        if is_active {
            ui.panel(r, fill, tk.radius.md, p.border);
        } else {
            ui.fill(r, fill, tk.radius.md);
        }
        (fill, r)
    } else {
        let base = if is_active { p.bg_elevated } else { p.bg_surface };
        let fill = ui.theme.interactive_fill(base, resp.hover_t, resp.press_t);
        let shape = r.scale_center(1.0 - (1.0 - tk.state.pressed_scale) * resp.press_t);
        ui.panel(shape, fill, tk.radius.md, if is_active { p.border_strong } else { p.border });
        (fill, shape)
    };
    let (c, half) = (shape.center(), tk.icon.size * 0.5);
    let dim = if t.hibernated { tk.state.dimmed } else { 1.0 };
    favicon(ui, t.url(), Rect::new(c.x - half, c.y - half, tk.icon.size, tk.icon.size), fill, dim);
    if t.audible {
        let dot = Rect::new(shape.right() - 10.0, shape.y + 6.0, 4.0, 4.0);
        ui.fill(dot, if t.muted { p.text_tertiary } else { p.text_secondary }, tk.radius.full);
    }
    if resp.focused {
        ui.focus_ring(r, tk.radius.md);
    }
    chosen(ui, &resp, t, r, actions);
}

/// What the pointer and the keyboard do with a tab, pinned or not.
fn chosen(ui: &Ui, resp: &crate::ui::Response, t: &Tab, r: Rect, actions: &mut Vec<Action>) {
    if resp.press_started || (resp.clicked && resp.focused) {
        actions.push(Action::Activate(t.id));
    }
    if let Some(m) = ui.input.mouse.filter(|_| resp.press_started) {
        actions.push(Action::Arrange(Do::Grab(Dragged::Tab(t.id), m)));
    }
    arrange::wants_menu(ui, resp, Of::Tab(t.id), r, actions);
}

/// The tabs along the top of the window.
fn tab_strip(ui: &mut Ui, shell: &mut Shell, r: Rect, actions: &mut Vec<Action>) {
    enum Part {
        Pinned(Tab),
        Group(TabGroup),
        Tab(Tab),
    }
    let tk = ui.theme.tokens;
    let p = *ui.theme.p();
    let bg = p.bg_sidebar;
    ui.drag_region(r);
    let (b, gap) = (tk.size.icon_button, tk.space.s1);
    let by = r.y + ((r.h - b) * 0.5).round();
    let mut x = r.x + tk.space.s2 + if shell.native_traffic_lights { 76.0 } else { 0.0 };
    if shell.browser.workspaces.len() > 1 {
        x = workspace_dots(ui, shell, x, by, r.w * 0.2, bg, actions) + gap;
    }
    // Room to drag the window by stays free.
    let end = r.right() - captions_width(shell, &tk) - tk.space.s8;

    let ws = shell.browser.workspace();
    let active = ws.active;
    let mut parts: Vec<Part> = Vec::new();
    if shell.settings.bool("layout.pinned") {
        parts.extend(shell.browser.essentials.iter().cloned().map(Part::Pinned));
    }
    let mut seen: Vec<GroupId> = Vec::new();
    for t in &ws.tabs {
        match t.group.and_then(|g| ws.groups.iter().find(|x| x.id == g)) {
            None => parts.push(Part::Tab(t.clone())),
            Some(g) if !seen.contains(&g.id) => {
                seen.push(g.id);
                parts.push(Part::Group(g.clone()));
                parts.extend(ws.tabs.iter().filter(|x| x.group == Some(g.id) && ws.is_shown(x)).cloned().map(Part::Tab));
            }
            Some(_) => {}
        }
    }
    let meta = tk.type_.meta;
    let mut widths: Vec<f32> = Vec::new();
    for part in &parts {
        widths.push(match part {
            Part::Pinned(_) => tk.size.tab,
            Part::Group(g) => (ui.measure(&meta, &g.name).width.min(160.0) + tk.icon.size + tk.space.s8).ceil(),
            Part::Tab(_) => 0.0,
        });
    }
    let tabs = parts.iter().filter(|q| matches!(q, Part::Tab(_))).count().max(1) as f32;
    let fixed: f32 = widths.iter().sum::<f32>() + parts.len() as f32 * gap;
    let room = (end - x - b - gap).max(0.0);
    let tab_w = ((room - fixed) / tabs).clamp(88.0, 220.0).floor();
    widths.iter_mut().filter(|w| **w == 0.0).for_each(|w| *w = tab_w);
    let total: f32 = widths.iter().sum::<f32>() + parts.len() as f32 * gap;

    // More than fit are scrolled, by the wheel and so that the active one is in sight.
    let list = Rect::new(x, r.y, room.min(total), r.h);
    let max_scroll = (total - gap - list.w).max(0.0);
    if ui.input.mouse.is_some_and(|m| list.contains(m)) && !shell.arrange.is_open() {
        shell.list_scroll += ui.input.scroll + ui.input.scroll_x;
    }
    let mut at = 0.0;
    let mut front = None;
    for (i, (part, w)) in parts.iter().zip(&widths).enumerate() {
        if let Part::Pinned(t) | Part::Tab(t) = part
            && Some(t.id) == active
        {
            front = Some(((t.id, i), at, *w));
        }
        at += w + gap;
    }
    keep_in_view(ui, shell, front, list.w);
    shell.list_scroll = shell.list_scroll.clamp(0.0, max_scroll);
    let scroll = ui.animate(id("strip.scroll"), shell.list_scroll, tk.motion.scroll).round();
    let prev = ui.push_clip(list);
    let ty = r.y + ((r.h - tk.size.tab) * 0.5).round();
    let mut at = x - scroll;
    let mut pins: Option<Rect> = None;
    for (part, w) in parts.iter().zip(&widths) {
        let tr = Rect::new(at, ty, *w, tk.size.tab);
        at += w + gap;
        if tr.right() < list.x || tr.x > list.right() {
            continue;
        }
        let item = match part {
            Part::Group(g) => {
                group_row(ui, shell, g, None, tr, actions);
                Item::Group(g.id)
            }
            Part::Tab(t) => {
                tab_row(ui, shell, t, 0, false, tr, actions);
                // Which group it is in.
                if let Some(g) = t.group.and_then(|g| shell.browser.workspace().group(g)) {
                    let line = Rect::new(tr.x + tk.space.s2, tr.bottom() + 1.0, tr.w - tk.space.s4, 2.0);
                    ui.fill(line, arrange::color(&p, g.color), 1.0);
                }
                Item::Tab(t.id, t.group)
            }
            Part::Pinned(t) => {
                pin_tile(ui, shell, t, tr, true, actions);
                pins = Some(pins.map_or(tr, |r| Rect::new(r.x, r.y, tr.right() - r.x, r.h)));
                Item::Pin(t.id)
            }
        };
        shell.arrange.places.items.push((tr, item));
    }
    ui.restore_clip(prev);
    let places = &mut shell.arrange.places;
    places.across = true;
    if shell.settings.bool("layout.pinned") {
        // (Without pinned tabs, they are pinned before the first tab.)
        let none = Rect::new(list.x, r.y, tk.space.s2, r.h);
        places.pins = match pins.or(shell.browser.essentials.is_empty().then_some(none).filter(|_| scroll == 0.0)) {
            Some(z) => Rect::new(z.x - tk.space.s2, r.y, z.w + tk.space.s2, r.h + tk.space.s2),
            None => Rect::default(),
        };
    }
    places.list = Rect::new(list.x, r.y, (end - list.x).max(0.0), r.h + tk.space.s2);
    (places.ends, places.max_scroll) = ((list.x, list.right()), max_scroll);
    let plus = Rect::new(list.right() + gap, by, b, b);
    let resp = ui.icon_button(id("strip.newtab"), Icon::Plus, plus, bg, true);
    if resp.hovered || resp.focused {
        shell.tip = Some(("New tab".into(), Some(Command::NewTab), plus));
    }
    if resp.clicked {
        actions.push(Action::Run(Command::NewTab));
    }
}

/// Scrolls the list to the tab in front if that is another one than before, or elsewhere in
/// it. `front`: the tab, where it starts and how long it is, in a list of which `room` shows.
fn keep_in_view(ui: &mut Ui, shell: &mut Shell, front: Front, room: f32) {
    if shell.in_view == front.map(|f| f.0) || shell.arrange.drag.is_some() {
        return;
    }
    shell.in_view = front.map(|f| f.0);
    if let Some((_, at, long)) = front {
        shell.list_scroll = shell.list_scroll.min(at).max(at + long - room);
        ui.wants_redraw = true;
    }
}

/// A server's name in the room there is. Its end says whose it is, so the start goes.
fn end_of(ui: &mut Ui, style: &oxide_gfx::TextStyle, host: String, w: f32) -> String {
    if ui.measure(style, &host).width <= w {
        return host;
    }
    let from: Vec<usize> = host.char_indices().map(|(i, _)| i).collect();
    let cut = |i: usize| format!("…{}", &host[from[i]..]);
    let i = (0..from.len()).collect::<Vec<_>>().partition_point(|&i| ui.measure(style, &cut(i)).width > w);
    cut(i.min(from.len() - 1))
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
                SecurityState::Internal => t.url().to_string(),
                _ => oxide_core::site_name(t.url()),
            };
            (icon, text)
        }
        None => (Icon::Search, "Search or enter address".into()),
    };
    let ir = Rect::new(field.x + tk.space.s3, field.y, tk.icon.size, field.h);
    ui.icon(icon, ir, p.text_primary, tk.icon.rest_opacity * 0.85, fill);
    let mut end = field.right() - tk.space.s3;
    if shell.private {
        // (The word where there is room, or else its sign alone.)
        let w = ui.measure(&tk.type_.badge, "Private").width;
        let word = field.w > 180.0 + w;
        if word {
            let r = Rect::new(end - w - 1.0, field.y, w + 1.0, field.h);
            ui.label(&tk.type_.badge, "Private", r, p.text_primary, Align::End, Some(fill));
            end = r.x - tk.space.s1;
        }
        ui.icon(Icon::EyeOff, Rect::new(end - tk.icon.size, field.y, tk.icon.size, field.h), p.text_primary, 1.0, fill);
        end -= tk.icon.size + tk.space.s2;
    }
    let tr = Rect::new(ir.right() + tk.space.s2, field.y, end - ir.right() - tk.space.s2, field.h);
    let style = tk.type_.url;
    let color = if tab.is_some() { p.text_secondary } else { p.text_tertiary };
    let text = if tab.is_some_and(|t| !t.is_internal()) { end_of(ui, &style, text, tr.w) } else { text };
    ui.label(&style, &text, tr, color, Align::Start, Some(fill));
    if resp.clicked {
        let url = tab.map(|t| t.url().to_string());
        actions.push(Action::OpenPalette(url, Target::CurrentTab));
    }
}

enum Row<'a> {
    Group { group: &'a TabGroup, count: usize },
    Tab { tab: &'a Tab, depth: u8, last_in_group: bool },
    NewTab,
}

/// The tab in front, which one it is in the list, where it starts there and how long it is.
type Front = Option<((oxide_core::TabId, usize), f32, f32)>;

/// Tree-style tab list. Returns the content height, and where the tab in front is.
fn tab_list(ui: &mut Ui, shell: &Shell, list: Rect, items: &mut Vec<(Rect, Item)>, actions: &mut Vec<Action>) -> (f32, Front) {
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
                rows.push(Row::Group { group, count: members.len() });
                let shown: Vec<&Tab> = members.into_iter().filter(|t| ws.is_shown(t)).collect();
                let n = shown.len();
                rows.extend(shown.into_iter().enumerate().map(|(i, tab)| Row::Tab { tab, depth: 1, last_in_group: i + 1 == n }));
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
    let mut front = None;
    for (i, row) in rows.iter().enumerate() {
        let h = match row {
            Row::Group { .. } => tk.size.group_header,
            _ => tk.size.tab,
        };
        let rr = Rect::new(list.x + pad, y, list.w - 2.0 * pad, h);
        if let Row::Tab { tab, .. } = row
            && ws.active == Some(tab.id)
        {
            front = Some(((tab.id, i), y - start, h));
        }
        // Skip work for rows that are scrolled out of view, but keep their height.
        if rr.bottom() >= list.y && rr.y <= list.bottom() {
            match *row {
                Row::Group { group, count } => {
                    items.push((rr, Item::Group(group.id)));
                    group_row(ui, shell, group, Some(count), rr, actions);
                }
                Row::Tab { tab, depth, last_in_group } => {
                    items.push((rr, Item::Tab(tab.id, tab.group)));
                    tab_row(ui, shell, tab, depth, last_in_group, rr, actions);
                }
                Row::NewTab => new_tab_row(ui, rr, actions),
            }
        }
        y += h + if matches!(row, Row::Group { .. }) { 0.0 } else { 2.0 };
    }
    ui.restore_clip(prev);
    (y - start, front)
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

fn group_row(ui: &mut Ui, shell: &Shell, group: &TabGroup, count: Option<usize>, r: Rect, actions: &mut Vec<Action>) {
    let tk = ui.theme.tokens;
    let p = *ui.theme.p();
    let (g, name, collapsed) = (group.id, group.name.as_str(), group.collapsed);
    let resp = ui.interact(id(("group", g.0)), r, true);
    let bg = p.bg_sidebar;
    let fill = ui.theme.interactive_fill(bg, 1.0, resp.press_t);
    let under = bg.mix(fill, resp.hover_t);
    ui.fill(r, bg.with_alpha(0.0).mix(fill, resp.hover_t), tk.radius.sm);
    let chev = if collapsed { Icon::ChevronRight } else { Icon::ChevronDown };
    let ir = Rect::new(r.x + tk.space.s1, r.y, tk.icon.size, r.h);
    ui.icon(chev, ir.inset_xy(2.0, 0.0), p.text_primary, tk.icon.rest_opacity * 0.8, under);
    let mut count_buf = [0u8; 8];
    let count_s = count.map_or("", |n| fmt_usize(n, &mut count_buf));
    let style = tk.type_.badge;
    let count_w = if count.is_some() { tk.space.s8 } else { tk.space.s2 };
    let cr = Rect::new(r.right() - count_w, r.y, count_w - tk.space.s2, r.h);
    ui.label(&style, count_s, cr, p.text_tertiary, Align::End, None);
    let dr = Rect::new(ir.right() + tk.space.s1, r.y, tk.space.s2, r.h);
    arrange::dot(ui, dr, arrange::color(&p, group.color));
    let x = dr.right() + tk.space.s2;
    let tr = Rect::new(x, r.y, cr.x - x - if count.is_some() { tk.space.s1 } else { 0.0 }, r.h);
    let title = tk.type_.meta;
    ui.label(&title, name, tr, p.text_secondary, Align::Start, Some(under));
    if resp.focused {
        ui.focus_ring(r, tk.radius.sm);
    }
    if let Some(m) = ui.input.mouse.filter(|_| resp.press_started) {
        actions.push(Action::Arrange(Do::Grab(Dragged::Group(g), m)));
    }
    if resp.clicked && !shell.arrange.drag.is_some_and(|d| d.moving) {
        actions.push(Action::ToggleGroup(g));
    }
    arrange::wants_menu(ui, &resp, Of::Group(g), r, actions);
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
        let group = tab.group.and_then(|g| shell.browser.workspace().group(g));
        ui.hairline_v(gx, r.y, gh, group.map_or(p.border_strong, |g| arrange::color(&p, g.color)));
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
    } else {
        chosen(ui, &resp, tab, r, actions);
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
        actions.push(Action::Run(Command::NewTab));
    }
}

// ---------------------------------------------------------------------------------------
// Compact top bar

/// Minimize, maximize and close, at the right of `r` (Windows and Linux).
fn caption_buttons(ui: &mut Ui, shell: &Shell, r: Rect, actions: &mut Vec<Action>) {
    if shell.native_traffic_lights {
        return;
    }
    let tk = ui.theme.tokens;
    let p = *ui.theme.p();
    let bg = p.bg_sidebar;
    let mut right = r.right();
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
}

fn top_bar(ui: &mut Ui, shell: &mut Shell, r: Rect, at: TabsAt, sb_t: f32, actions: &mut Vec<Action>) {
    let tk = ui.theme.tokens;
    let p = *ui.theme.p();
    let bg = p.bg_sidebar;
    ui.drag_region(r);
    let b = tk.size.icon_button;
    let step = b + tk.space.s1;
    let by = r.y + ((r.h - b) * 0.5).round();
    let strip = at == TabsAt::Top && sb_t >= 0.5;
    // The address is here where no sidebar has it.
    let address = at == TabsAt::Top || sb_t < 0.5 || shell.settings.get("layout.address") == "top";
    let nav = if address { crate::layout::at(&shell.settings, "layout.nav") } else { Vec::new() };

    let mut x = r.x + tk.space.s2 + if shell.native_traffic_lights && !strip && (at != TabsAt::Left || sb_t < 0.5) { 76.0 } else { 0.0 };
    let end = r.right() - tk.space.s2 - if strip { 0.0 } else { captions_width(shell, &tk) };

    // Right: the buttons the user wants here; with the tabs above, those of the foot too.
    let mut buttons = crate::layout::at(&shell.settings, "layout.top");
    if at == TabsAt::Top {
        for name in crate::layout::at(&shell.settings, "layout.foot") {
            if !buttons.contains(&name) && !nav.contains(&name) {
                buttons.push(name);
            }
        }
    }
    // The address always has a place, and leads to the palette, which has what there is no
    // room for. The buttons beside it share the rest.
    let mut nav = nav;
    let least = if address { 140.0 + tk.space.s1 + tk.space.s4 } else { 0.0 };
    let room = ((end - x - least) / step).max(0.0) as usize;
    let beside = room - buttons.len().min(if nav.is_empty() { room } else { room.div_ceil(2) });
    crate::layout::fit(&mut nav, beside);
    crate::layout::fit(&mut buttons, room - nav.len());
    let mut right = end + tk.space.s1 - buttons.len() as f32 * step;
    let first = right;
    for name in buttons {
        crate::layout::draw(ui, shell, "layout.top", name, Rect::new(right, by, b, b), bg, actions);
        right += step;
    }
    let right = first;

    // Left: page identity, or the address with its buttons.
    if address {
        for name in nav {
            crate::layout::draw(ui, shell, "layout.nav", name, Rect::new(x, by, b, b), bg, actions);
            x += step;
        }
        x += tk.space.s1;
        let most = if at == TabsAt::Top || shell.settings.get("layout.address") == "top" { 900.0 } else { 480.0 };
        let fw = (right - x - tk.space.s4).clamp(0.0, most);
        omnibox_field(ui, shell, Rect::new(x, by, fw, b), actions);
    } else if let Some(tab) = shell.browser.active_tab().filter(|_| shell.settings.bool("layout.title")) {
        x += tk.space.s1;
        let style = tk.type_.title;
        let avail = (right - x - tk.space.s4).max(0.0);
        let title_w = ui.measure(&style, &tab.title).width.min(avail * 0.6);
        let tr = Rect::new(x, r.y, title_w, r.h);
        ui.label(&style, &tab.title, tr, p.text_primary, Align::Start, Some(bg));
        let ux = tr.right() + tk.space.s3;
        let url_style = tk.type_.url;
        let ur = Rect::new(ux, r.y, (right - ux - tk.space.s4).max(0.0), r.h);
        ui.label(&url_style, &oxide_core::shown_url(tab.url()), ur, p.text_tertiary, Align::Start, Some(bg));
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
        shell.panes.push((tab_id, inner));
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
    shell.palette.refresh(&shell.browser, &shell.settings);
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
        // What finishes the address: selected, as the next key takes its place.
        if let Some(c) = pal.completion.as_ref().filter(|_| pal.selected == 0 && pal.preedit.is_empty()) {
            let rest = Rect::new(x + m.width, ty, ui.measure(&style, &c.rest).width, style.line_height);
            ui.fill(rest, p.accent.fade(0.28 * t), 0.0);
            ui.text_at(&style, &c.rest, rest.x, ty, p.text_primary.fade(t));
        }
        ui.restore_clip(prev_t);
    }
    let at = if pal.query.is_empty() { 0.0 } else { ui.measure(&style, &pal.query).width.min(text_r.w - 2.0) };
    pal.caret.set(Rect::new(text_r.x + at, text_r.y, 1.0, text_r.h));
    if !pal.preedit.is_empty() {
        let ty = text_r.y + ((text_r.h - style.line_height) * 0.5).round();
        let r = Rect::new(text_r.x + at, ty, ui.measure(&style, &pal.preedit).width.min(text_r.w - at), style.line_height);
        ui.fill(r, bg, 0.0);
        ui.fill(Rect::new(r.x, r.bottom() - 1.0, r.w, 1.0), p.text_primary.fade(t), 0.0);
        let prev_t = ui.push_clip(text_r);
        ui.text_at(&style, &pal.preedit, r.x, ty, p.text_primary.fade(t));
        ui.restore_clip(prev_t);
    }
    // Caret, blinking from the moment the palette opened.
    let since = ui.now.saturating_duration_since(pal.opened_at).as_secs_f32();
    let blink_on = !tk.motion.caret_blink.is_finite() || ((since / tk.motion.caret_blink) as u32).is_multiple_of(2);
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
