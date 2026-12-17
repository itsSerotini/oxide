//! Docked DevTools: a pane under the page with three panels.
//!
//! - **Elements**: the DOM tree of the active tab's page snapshot (`Page.document`) and
//!   the computed style of the selected element (`Page.styles`). The picker selects
//!   an element by pointing at it in the page (`DisplayList::hit_at`).
//! - **Console**: the tab's console output, plus an input that runs code in the page.
//! - **Network**: the tab's requests since it navigated, with a waterfall.
//!
//! Everything is read on the browser side: the page snapshot for the DOM and styles,
//! and the tab's [`SharedLog`] (set each frame by `app.rs`) for console and network.

use std::collections::HashSet;

use oxide_core::TabId;
use oxide_core::devtools::{ConsoleSource, LogLevel, SharedLog};
use oxide_core::page::Page;
use oxide_css::style::ComputedStyle;
use oxide_css::values::{ColorValue, Rgba};
use oxide_gfx::{Quad, Rect};
use oxide_html::{Document, NodeData, NodeId};
use oxide_layout::display::DisplayList;

use crate::icons::Icon;
use crate::shell::{Action, Shell};
use crate::ui::{Align, CursorKind, Ui, id};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Panel {
    #[default]
    Elements,
    Console,
    Network,
}

impl Panel {
    const ALL: [Panel; 3] = [Panel::Elements, Panel::Console, Panel::Network];

    fn title(self) -> &'static str {
        match self {
            Panel::Elements => "Elements",
            Panel::Console => "Console",
            Panel::Network => "Network",
        }
    }
}

/// Requests that need the loader (`app.rs` carries them out).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DevToolsAction {
    Eval { tab: TabId, source: String },
}

#[derive(Default)]
pub struct DevTools {
    pub open: bool,
    /// Height of the dock in logical px (0: the default).
    pub height: f32,
    pub panel: Panel,
    /// The tab the selection and tree state belong to.
    pub tab: Option<TabId>,
    pub selected: Option<NodeId>,
    /// The element to outline in the page this frame (tree hover or picker hover).
    pub hovered: Option<NodeId>,
    pub expanded: HashSet<NodeId>,
    /// Pointing at the page selects an element instead of interacting with it.
    pub picking: bool,
    /// Scroll the selected row into view on the next frame.
    reveal: bool,
    pub tree_scroll: f32,
    pub style_scroll: f32,
    /// Distance scrolled up from the newest console entry.
    pub console_scroll: f32,
    pub net_scroll: f32,
    /// The console's input line and whether it has keyboard focus.
    pub input: String,
    pub input_focused: bool,
    pub history: Vec<String>,
    history_pos: Option<usize>,
    /// The active tab's log, set by `app.rs` every frame.
    pub log: Option<SharedLog>,
    drag: Option<(f32, f32)>,
}

impl std::fmt::Debug for DevTools {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DevTools").field("open", &self.open).field("panel", &self.panel).field("selected", &self.selected).finish()
    }
}

const DEFAULT_HEIGHT: f32 = 320.0;
const MIN_HEIGHT: f32 = 160.0;
const ROW: f32 = 20.0;
const INDENT: f32 = 12.0;

impl DevTools {
    pub fn toggle(&mut self) {
        self.open = !self.open;
        if !self.open {
            self.picking = false;
            self.input_focused = false;
        }
    }

    /// Opens DevTools with the element picker on (or turns the picker off).
    pub fn toggle_picker(&mut self) {
        self.open = true;
        self.panel = Panel::Elements;
        self.picking = !self.picking;
    }

    /// Selects `node` and expands its ancestors so its row shows.
    pub fn select(&mut self, doc: &Document, node: NodeId) {
        self.selected = Some(node);
        let mut n = doc.node(node).parent;
        while let Some(p) = n {
            self.expanded.insert(p);
            n = doc.node(p).parent;
        }
        self.reveal = true;
    }

    /// Console keyboard input. Returns true when `source` should be evaluated.
    pub fn submit(&mut self) -> Option<String> {
        let source = std::mem::take(&mut self.input);
        if source.trim().is_empty() {
            return None;
        }
        if self.history.last() != Some(&source) {
            self.history.push(source.clone());
        }
        self.history_pos = None;
        self.console_scroll = 0.0;
        Some(source)
    }

    /// Up/down through earlier inputs.
    pub fn recall(&mut self, older: bool) {
        if self.history.is_empty() {
            return;
        }
        let last = self.history.len() - 1;
        let pos = match (self.history_pos, older) {
            (None, true) => Some(last),
            (None, false) => None,
            (Some(p), true) => Some(p.saturating_sub(1)),
            (Some(p), false) if p < last => Some(p + 1),
            (Some(_), false) => None,
        };
        self.history_pos = pos;
        self.input = pos.map_or_else(String::new, |p| self.history[p].clone());
    }

    /// Resets per-tab state when the active tab changes.
    fn follow(&mut self, tab: TabId) {
        if self.tab != Some(tab) {
            self.tab = Some(tab);
            self.selected = None;
            self.expanded.clear();
            self.tree_scroll = 0.0;
            self.console_scroll = 0.0;
            self.net_scroll = 0.0;
        }
    }
}

/// Splits the viewport area between the page and the dock (`t` animates the dock in).
pub fn split(shell: &DevTools, area: Rect, t: f32, gap: f32) -> (Rect, Option<Rect>) {
    if t <= 0.001 {
        return (area, None);
    }
    let want = if shell.height > 0.0 { shell.height } else { DEFAULT_HEIGHT };
    let h = (want.clamp(MIN_HEIGHT, (area.h - MIN_HEIGHT).max(MIN_HEIGHT)) * t).round();
    let page = Rect::new(area.x, area.y, area.w, (area.h - h - gap).max(0.0));
    (page, Some(Rect::new(area.x, page.bottom() + gap, area.w, h)))
}

fn active_page(shell: &Shell) -> Option<(TabId, std::sync::Arc<Page>)> {
    let tab = shell.browser.active_tab()?;
    match &tab.load {
        oxide_core::LoadState::Loaded(p) => Some((tab.id, p.clone())),
        _ => None,
    }
}

pub fn draw(ui: &mut Ui, shell: &mut Shell, dock: Rect, radius: f32, actions: &mut Vec<Action>) {
    let tk = ui.theme.tokens;
    let p = *ui.theme.p();
    ui.quad(Quad::rect(dock, p.bg_canvas).radius(radius).border(tk.size.hairline, p.border));
    let inner = dock.inset(tk.size.hairline);
    let prev = ui.push_clip(inner);
    // Clicks anywhere in the dock leave the console input unless they land on it.
    if ui.input.pressed && ui.input.mouse.is_some_and(|m| inner.contains(m)) {
        shell.devtools.input_focused = false;
    }
    ui.block(id("devtools.dock"), inner);

    // Resize grip along the top edge.
    let grip = Rect::new(inner.x, dock.y - tk.space.s1, inner.w, tk.space.s2);
    let g = ui.interact(id("devtools.grip"), grip, false);
    if g.hovered || shell.devtools.drag.is_some() {
        ui.cursor = CursorKind::ResizeNs;
    }
    if let Some(m) = ui.input.mouse {
        if g.press_started {
            shell.devtools.drag = Some((m.y, dock.h));
        }
        if let Some((y0, h0)) = shell.devtools.drag {
            if ui.input.down {
                shell.devtools.height = (h0 + (y0 - m.y)).max(MIN_HEIGHT).round();
            } else {
                shell.devtools.drag = None;
            }
        }
    }

    let header = Rect::new(inner.x, inner.y, inner.w, tk.space.s8);
    header_bar(ui, shell, header);
    ui.hairline_h(inner.x, header.bottom(), inner.w, p.border);
    let body = Rect::new(inner.x, header.bottom() + tk.size.hairline, inner.w, inner.bottom() - header.bottom() - tk.size.hairline);

    match active_page(shell) {
        None => {
            let meta = tk.type_.meta;
            ui.label(
                &meta,
                "Nothing to inspect: this tab has no loaded page.",
                body.inset(tk.space.s4),
                p.text_tertiary,
                Align::Start,
                None,
            );
        }
        Some((tab, page)) => {
            shell.devtools.follow(tab);
            match shell.devtools.panel {
                Panel::Elements => elements(ui, shell, tab, &page, body),
                Panel::Console => console(ui, shell, tab, body, actions),
                Panel::Network => network(ui, shell, body),
            }
        }
    }
    ui.restore_clip(prev);
}

fn header_bar(ui: &mut Ui, shell: &mut Shell, r: Rect) {
    let tk = ui.theme.tokens;
    let p = *ui.theme.p();
    let style = tk.type_.title;
    let mut x = r.x + tk.space.s2;
    for panel in Panel::ALL {
        let w = (ui.measure(&style, panel.title()).width + tk.space.s6).ceil();
        let tr = Rect::new(x, r.y + tk.space.s1, w, r.h - tk.space.s2);
        let resp = ui.interact(id(("devtools.tab", panel.title())), tr, true);
        let active = shell.devtools.panel == panel;
        if active {
            ui.fill(tr, p.bg_hover, tk.radius.sm);
        } else if resp.hover_t > 0.0 {
            ui.fill(tr, p.bg_hover.fade(0.6 * resp.hover_t), tk.radius.sm);
        }
        let color = if active { p.text_primary } else { p.text_secondary };
        ui.label(&style, panel.title(), tr, color, Align::Center, None);
        if resp.focused {
            ui.focus_ring(tr, tk.radius.sm);
        }
        if resp.clicked {
            shell.devtools.panel = panel;
        }
        x = tr.right() + tk.space.s1;
    }

    let size = tk.size.icon_button;
    let close = Rect::new(r.right() - tk.space.s1 - size, r.y + (r.h - size) * 0.5, size, size);
    if ui.icon_button(id("devtools.close"), Icon::X, close, p.bg_canvas, true).clicked {
        shell.devtools.toggle();
    }
    let pick = Rect::new(close.x - tk.space.s1 - size, close.y, size, size);
    if shell.devtools.picking {
        ui.fill(pick, p.bg_hover, tk.radius.sm);
    }
    if ui.icon_button(id("devtools.pick"), Icon::Crosshair, pick, p.bg_canvas, true).clicked {
        shell.devtools.picking = !shell.devtools.picking;
        shell.devtools.panel = Panel::Elements;
    }
    if shell.devtools.panel == Panel::Console {
        let clear = Rect::new(pick.x - tk.space.s1 - size, close.y, size, size);
        if ui.icon_button(id("devtools.clear"), Icon::Trash, clear, p.bg_canvas, true).clicked
            && let Some(log) = &shell.devtools.log
        {
            log.lock().clear_console();
        }
    }
}

// ---------------------------------------------------------------------------------------
// Elements

struct Row {
    node: NodeId,
    depth: usize,
    expandable: bool,
}

fn shown(doc: &Document, n: NodeId) -> bool {
    match &doc.node(n).data {
        NodeData::Text(t) => !t.trim().is_empty(),
        NodeData::Document => false,
        _ => true,
    }
}

fn tree_rows(doc: &Document, expanded: &HashSet<NodeId>) -> Vec<Row> {
    let mut rows = Vec::new();
    let mut stack: Vec<(NodeId, usize)> = doc.children(Document::ROOT).filter(|&c| shown(doc, c)).map(|c| (c, 0)).collect();
    stack.reverse();
    while let Some((n, depth)) = stack.pop() {
        let kids: Vec<NodeId> = doc.children(n).filter(|&c| shown(doc, c)).collect();
        rows.push(Row { node: n, depth, expandable: !kids.is_empty() });
        if !kids.is_empty() && expanded.contains(&n) {
            stack.extend(kids.into_iter().rev().map(|c| (c, depth + 1)));
        }
    }
    rows
}

fn node_label(doc: &Document, n: NodeId, open: bool) -> String {
    match &doc.node(n).data {
        NodeData::Element(e) => {
            let mut s = format!("<{}", e.name);
            for a in e.attrs.iter().take(4) {
                let v: String = a.value.chars().take(48).collect();
                s.push_str(&format!(" {}=\"{v}\"", a.name));
            }
            if e.attrs.len() > 4 {
                s.push_str(" …");
            }
            s.push('>');
            if !open && doc.children(n).any(|c| shown(doc, c)) {
                s.push_str(&format!("…</{}>", e.name));
            }
            s
        }
        NodeData::Text(t) => {
            let t: String = t.split_whitespace().collect::<Vec<_>>().join(" ");
            let short: String = t.chars().take(96).collect();
            format!("\"{short}{}\"", if t.chars().count() > 96 { "…" } else { "" })
        }
        NodeData::Comment(c) => format!("<!--{}-->", c.chars().take(64).collect::<String>()),
        NodeData::Doctype { name } => format!("<!DOCTYPE {name}>"),
        NodeData::Document => "#document".into(),
    }
}

fn elements(ui: &mut Ui, shell: &mut Shell, tab: TabId, page: &Page, r: Rect) {
    let tk = ui.theme.tokens;
    let p = *ui.theme.p();
    let doc = &*page.document;
    let dt = &mut shell.devtools;
    if dt.expanded.is_empty() {
        // Start with <html> and <body> open.
        for n in doc.descendants(Document::ROOT) {
            if doc.element(n).is_some_and(|e| matches!(&*e.name, "html" | "body")) {
                dt.expanded.insert(n);
            }
        }
    }
    let tree_w = (r.w * 0.6).round();
    let tree = Rect::new(r.x, r.y, tree_w, r.h);
    let styles = Rect::new(r.x + tree_w + tk.size.hairline, r.y, r.w - tree_w - tk.size.hairline, r.h);
    ui.hairline_v(tree.right(), r.y, r.h, p.border);

    // Tree.
    let rows = tree_rows(doc, &dt.expanded);
    let content_h = rows.len() as f32 * ROW + tk.space.s2;
    if dt.reveal
        && let Some(i) = dt.selected.and_then(|s| rows.iter().position(|row| row.node == s))
    {
        let y = i as f32 * ROW;
        if y < dt.tree_scroll || y + ROW > dt.tree_scroll + tree.h {
            dt.tree_scroll = (y - tree.h * 0.4).max(0.0);
        }
        dt.reveal = false;
    }
    if ui.input.mouse.is_some_and(|m| tree.contains(m)) {
        dt.tree_scroll += ui.input.scroll;
    }
    dt.tree_scroll = dt.tree_scroll.clamp(0.0, (content_h - tree.h).max(0.0));
    let prev = ui.push_clip(tree);
    let mono = tk.type_.url;
    let first = (dt.tree_scroll / ROW).floor() as usize;
    let mut hovered = None;
    for (i, row) in rows.iter().enumerate().skip(first).take((tree.h / ROW).ceil() as usize + 1) {
        let y = tree.y + tk.space.s1 + i as f32 * ROW - dt.tree_scroll;
        let rr = Rect::new(tree.x, y, tree.w, ROW);
        let resp = ui.interact(id(("devtools.row", row.node.0)), rr, false);
        let selected = dt.selected == Some(row.node);
        if selected {
            ui.fill(rr, p.border_strong, 0.0);
        } else if resp.hovered {
            ui.fill(rr, p.bg_hover, 0.0);
        }
        if resp.hovered {
            hovered = Some(row.node);
        }
        let x = tree.x + tk.space.s2 + row.depth as f32 * INDENT;
        let chevron = Rect::new(x, y + (ROW - 12.0) * 0.5, 12.0, 12.0);
        let open = dt.expanded.contains(&row.node);
        if row.expandable {
            let icon = if open { Icon::ChevronDown } else { Icon::ChevronRight };
            ui.icon(icon, chevron, p.text_secondary, 1.0, if selected { p.border_strong } else { p.bg_canvas });
        }
        let color = match doc.node(row.node).data {
            NodeData::Element(_) => p.text_primary,
            NodeData::Text(_) => p.text_secondary,
            _ => p.text_tertiary,
        };
        let tx = chevron.right() + tk.space.s1;
        let label = node_label(doc, row.node, open);
        ui.label(&mono, &label, Rect::new(tx, y + 2.0, tree.right() - tx - tk.space.s2, mono.line_height), color, Align::Start, None);
        if resp.clicked {
            let on_chevron = ui.input.mouse.is_some_and(|m| m.x < tx);
            if row.expandable && (on_chevron || ui.input.double_click) {
                if open {
                    dt.expanded.remove(&row.node);
                } else {
                    dt.expanded.insert(row.node);
                }
            }
            dt.selected = Some(row.node);
        }
    }
    ui.restore_clip(prev);
    if hovered.is_some() {
        dt.hovered = hovered;
    }

    // Computed style of the selection.
    let list = shell.layouts.get(&tab).map(|c| c.list.clone());
    let dt = &mut shell.devtools;
    let prev = ui.push_clip(styles);
    let label = tk.type_.label;
    let mut y = styles.y + tk.space.s2 - dt.style_scroll;
    let x = styles.x + tk.space.s3;
    let w = styles.w - tk.space.s6;
    ui.label(&label, "COMPUTED", Rect::new(x, y, w, label.line_height), p.text_tertiary, Align::Start, None);
    y += label.line_height + tk.space.s2;
    let Some(node) = dt.selected.filter(|n| doc.element(*n).is_some()) else {
        let meta = tk.type_.meta;
        ui.label(
            &meta,
            "Select an element in the tree or with the picker.",
            Rect::new(x, y, w, meta.line_height),
            p.text_tertiary,
            Align::Start,
            None,
        );
        ui.restore_clip(prev);
        return;
    };
    let mut lines: Vec<(String, String)> = Vec::new();
    if let Some(b) = list.as_deref().and_then(|l| node_box(l, node)) {
        lines.push(("box".into(), format!("{:.0}, {:.0}  {:.0} × {:.0}", b.x, b.y, b.w, b.h)));
    }
    if let Some(s) = page.styles.get(node) {
        lines.extend(computed_rows(s));
    }
    let content = (lines.len() as f32 * ROW) + label.line_height + tk.space.s4;
    if ui.input.mouse.is_some_and(|m| styles.contains(m)) {
        dt.style_scroll = (dt.style_scroll + ui.input.scroll).clamp(0.0, (content - styles.h).max(0.0));
    }
    let key_w = (w * 0.45).round();
    for (k, v) in &lines {
        if y + ROW >= styles.y && y <= styles.bottom() {
            ui.label(&mono, k, Rect::new(x, y, key_w - tk.space.s2, mono.line_height), p.text_secondary, Align::Start, None);
            ui.label(&mono, v, Rect::new(x + key_w, y, w - key_w, mono.line_height), p.text_primary, Align::Start, None);
        }
        y += ROW;
    }
    ui.restore_clip(prev);
}

/// The union of an element's hit rectangles: its border box (page coordinates).
pub fn node_box(list: &DisplayList, node: NodeId) -> Option<Rect> {
    let mut out: Option<Rect> = None;
    for (r, n) in &list.hits {
        if *n == node {
            let r = Rect::new(r.x, r.y, r.w, r.h);
            out = Some(match out {
                None => r,
                Some(o) => {
                    let (x0, y0) = (o.x.min(r.x), o.y.min(r.y));
                    Rect::new(x0, y0, o.right().max(r.right()) - x0, o.bottom().max(r.bottom()) - y0)
                }
            });
        }
    }
    out
}

fn rgba(c: Rgba) -> String {
    if c.a == 255 {
        format!("rgb({}, {}, {})", c.r, c.g, c.b)
    } else {
        format!("rgba({}, {}, {}, {:.2})", c.r, c.g, c.b, c.a as f32 / 255.0)
    }
}

fn color_value(c: &ColorValue, current: Rgba) -> String {
    match c {
        ColorValue::Rgba(c) => rgba(*c),
        ColorValue::CurrentColor => rgba(current),
    }
}

fn kebab<T: std::fmt::Debug>(v: &T) -> String {
    let s = format!("{v:?}");
    let mut out = String::new();
    for (i, ch) in s.chars().enumerate() {
        if ch.is_ascii_uppercase() {
            if i > 0 {
                out.push('-');
            }
            out.push(ch.to_ascii_lowercase());
        } else {
            out.push(ch);
        }
    }
    out
}

fn sides<T: std::fmt::Display + PartialEq>(s: &oxide_css::style::Sides<T>) -> String {
    if s.top == s.right && s.right == s.bottom && s.bottom == s.left {
        s.top.to_string()
    } else {
        format!("{} {} {} {}", s.top, s.right, s.bottom, s.left)
    }
}

/// The computed values DevTools lists, in a readable order.
pub fn computed_rows(s: &ComputedStyle) -> Vec<(String, String)> {
    let px = |v: f32| format!("{}px", (v * 100.0).round() / 100.0);
    let bw = oxide_css::style::Sides {
        top: px(s.border_width.top),
        right: px(s.border_width.right),
        bottom: px(s.border_width.bottom),
        left: px(s.border_width.left),
    };
    let mut rows: Vec<(&str, String)> = vec![
        ("display", kebab(&s.display)),
        ("position", kebab(&s.position)),
        ("width", s.width.to_string()),
        ("height", s.height.to_string()),
        ("margin", sides(&s.margin)),
        ("padding", sides(&s.padding)),
        ("border-width", sides(&bw)),
        ("color", rgba(s.color)),
        ("background-color", color_value(&s.background_color, s.color)),
        ("font-family", s.font_family.join(", ")),
        ("font-size", px(s.font_size)),
        ("font-weight", s.font_weight.to_string()),
        ("line-height", kebab(&s.line_height)),
        ("text-align", kebab(&s.text_align)),
        ("box-sizing", kebab(&s.box_sizing)),
        ("float", kebab(&s.float)),
        ("overflow", format!("{} {}", kebab(&s.overflow_x), kebab(&s.overflow_y))),
        ("opacity", s.opacity.to_string()),
        ("visibility", kebab(&s.visibility)),
        ("z-index", s.z_index.map_or_else(|| "auto".into(), |z| z.to_string())),
    ];
    if s.background_image.is_some() {
        rows.push((
            "background-image",
            match &s.background_image {
                Some(oxide_css::paint::ImageSource::Url(u)) => format!("url({u})"),
                Some(oxide_css::paint::ImageSource::Gradient(_)) => "gradient".into(),
                None => String::new(),
            },
        ));
    }
    if matches!(format!("{:?}", s.display).as_str(), "Flex" | "InlineFlex" | "Grid" | "InlineGrid") {
        rows.push(("flex-direction", kebab(&s.flex_direction)));
        rows.push(("flex-wrap", kebab(&s.flex_wrap)));
        rows.push(("justify-content", kebab(&s.justify_content)));
        rows.push(("align-items", kebab(&s.align_items)));
    }
    rows.push(("flex", format!("{} {} {}", s.flex_grow, s.flex_shrink, s.flex_basis)));
    rows.into_iter().map(|(k, v)| (k.to_string(), v)).collect()
}

// ---------------------------------------------------------------------------------------
// Console

fn console(ui: &mut Ui, shell: &mut Shell, tab: TabId, r: Rect, actions: &mut Vec<Action>) {
    let tk = ui.theme.tokens;
    let p = *ui.theme.p();
    let mono = tk.type_.url;
    let dt = &mut shell.devtools;
    let input_h = tk.space.s8;
    let list = Rect::new(r.x, r.y, r.w, r.h - input_h - tk.size.hairline);
    let input = Rect::new(r.x, list.bottom() + tk.size.hairline, r.w, input_h);
    ui.hairline_h(r.x, list.bottom(), r.w, p.border);

    // Lines, newest last: (text, level, source, first line of its entry).
    let mut lines: Vec<(String, LogLevel, ConsoleSource, bool)> = Vec::new();
    if let Some(log) = &dt.log {
        for e in log.lock().console.iter() {
            for (i, line) in e.text.lines().take(24).enumerate() {
                lines.push((line.to_string(), e.level, e.source, i == 0));
            }
        }
    }
    let content_h = lines.len() as f32 * ROW;
    if ui.input.mouse.is_some_and(|m| list.contains(m)) {
        dt.console_scroll -= ui.input.scroll;
    }
    dt.console_scroll = dt.console_scroll.clamp(0.0, (content_h - list.h + tk.space.s2).max(0.0));
    let prev = ui.push_clip(list);
    let bottom = list.bottom() - tk.space.s1 + dt.console_scroll;
    for (i, (text, level, source, first)) in lines.iter().enumerate().rev() {
        let y = bottom - (lines.len() - i) as f32 * ROW;
        if y + ROW < list.y {
            break;
        }
        if y > list.bottom() {
            continue;
        }
        let row = Rect::new(list.x, y, list.w, ROW);
        let (fg, bg) = match level {
            LogLevel::Error => (p.danger, Some(p.danger.fade(0.08))),
            LogLevel::Warn => (p.text_primary, Some(p.bg_hover)),
            LogLevel::Debug => (p.text_tertiary, None),
            LogLevel::Log => (if *source == ConsoleSource::Input { p.text_secondary } else { p.text_primary }, None),
        };
        if let Some(bg) = bg {
            ui.fill(row, bg, 0.0);
        }
        let marker = match (source, first) {
            (ConsoleSource::Input, true) => "›",
            (ConsoleSource::Result, true) => "‹",
            _ => "",
        };
        let mx = list.x + tk.space.s3;
        ui.label(&mono, marker, Rect::new(mx, y + 2.0, tk.space.s3, mono.line_height), p.text_tertiary, Align::Start, None);
        ui.label(&mono, text, Rect::new(mx + tk.space.s4, y + 2.0, list.w - tk.space.s8, mono.line_height), fg, Align::Start, None);
    }
    if lines.is_empty() {
        let meta = tk.type_.meta;
        ui.label(&meta, "No console output yet.", list.inset(tk.space.s4), p.text_tertiary, Align::Start, None);
    }
    ui.restore_clip(prev);

    // Input line.
    let resp = ui.interact(id("devtools.input"), input, false);
    if resp.hovered {
        ui.cursor = CursorKind::Text;
    }
    if resp.press_started {
        dt.input_focused = true;
    }
    let mx = input.x + tk.space.s3;
    let cy = input.y + (input.h - mono.line_height) * 0.5;
    ui.label(
        &mono,
        "›",
        Rect::new(mx, cy, tk.space.s3, mono.line_height),
        if dt.input_focused { p.text_primary } else { p.text_tertiary },
        Align::Start,
        None,
    );
    let tx = mx + tk.space.s4;
    let tw = input.right() - tx - tk.space.s3;
    if dt.input.is_empty() && !dt.input_focused {
        ui.label(&mono, "Run JavaScript in the page", Rect::new(tx, cy, tw, mono.line_height), p.text_tertiary, Align::Start, None);
    } else {
        let m = ui.label(&mono, &dt.input, Rect::new(tx, cy, tw, mono.line_height), p.text_primary, Align::Start, None);
        if dt.input_focused {
            let caret_x = (tx + m.width).min(input.right() - tk.space.s3);
            ui.fill(Rect::new(caret_x.round(), cy, 1.5, mono.line_height), p.text_primary, 0.0);
        }
    }
    let _ = (tab, actions);
}

/// The Enter key in the console: evaluates the input line in `tab`'s page.
pub fn submit_input(shell: &mut Shell) -> Option<Action> {
    let tab = shell.browser.active_tab().map(|t| t.id)?;
    let source = shell.devtools.submit()?;
    Some(Action::DevTools(DevToolsAction::Eval { tab, source }))
}

// ---------------------------------------------------------------------------------------
// Network

fn network(ui: &mut Ui, shell: &mut Shell, r: Rect) {
    let tk = ui.theme.tokens;
    let p = *ui.theme.p();
    let mono = tk.type_.url;
    let label = tk.type_.label;
    let dt = &mut shell.devtools;
    let Some(log) = dt.log.clone() else { return };
    let log = log.lock();

    // Columns: status, method, name, type, size, time, waterfall.
    let cols = [56.0, 64.0, 0.0, 64.0, 72.0, 64.0, (r.w * 0.22).round()];
    let fixed: f32 = cols.iter().sum::<f32>() + tk.space.s3 * 2.0;
    let name_w = (r.w - fixed).max(80.0);
    let widths = [cols[0], cols[1], name_w, cols[3], cols[4], cols[5], cols[6]];
    let titles = ["STATUS", "METHOD", "NAME", "TYPE", "SIZE", "TIME", "WATERFALL"];
    let head = Rect::new(r.x, r.y, r.w, tk.space.s6);
    let mut x = r.x + tk.space.s3;
    for (w, t) in widths.iter().zip(titles) {
        ui.label(
            &label,
            t,
            Rect::new(x, head.y + (head.h - label.line_height) * 0.5, w - tk.space.s2, label.line_height),
            p.text_tertiary,
            Align::Start,
            None,
        );
        x += w;
    }
    ui.hairline_h(r.x, head.bottom(), r.w, p.border);
    let list = Rect::new(r.x, head.bottom() + tk.size.hairline, r.w, r.bottom() - head.bottom() - tk.size.hairline);
    if log.network.is_empty() {
        let meta = tk.type_.meta;
        ui.label(
            &meta,
            "No requests since this page started loading. Reload to record them.",
            list.inset(tk.space.s4),
            p.text_tertiary,
            Align::Start,
            None,
        );
        return;
    }
    let content_h = log.network.len() as f32 * ROW;
    if ui.input.mouse.is_some_and(|m| list.contains(m)) {
        dt.net_scroll += ui.input.scroll;
    }
    dt.net_scroll = dt.net_scroll.clamp(0.0, (content_h - list.h).max(0.0));
    // The waterfall spans from the navigation's start to the last request's end.
    let span =
        log.network.iter().map(|n| (n.started.saturating_duration_since(log.started) + n.elapsed).as_secs_f32()).fold(0.001f32, f32::max);
    let prev = ui.push_clip(list);
    let first = (dt.net_scroll / ROW).floor() as usize;
    for (i, n) in log.network.iter().enumerate().skip(first).take((list.h / ROW).ceil() as usize + 1) {
        let y = list.y + i as f32 * ROW - dt.net_scroll;
        let failed = n.error.is_some() || n.status.is_some_and(|s| s >= 400);
        let fg = if failed { p.danger } else { p.text_primary };
        let name = n.url.rsplit('/').find(|s| !s.is_empty()).unwrap_or(&n.url).to_string();
        let status = match (n.status, n.from_cache) {
            (Some(s), true) => format!("{s} ⟲"),
            (Some(s), false) => s.to_string(),
            (None, _) => "failed".into(),
        };
        let size = if n.bytes >= 1024 { format!("{:.1} kB", n.bytes as f32 / 1024.0) } else { format!("{} B", n.bytes) };
        let cells = [status, n.method.clone(), name, kebab(&n.destination), size, format!("{} ms", n.elapsed.as_millis())];
        let mut x = r.x + tk.space.s3;
        for (k, (w, text)) in widths.iter().zip(cells.iter()).enumerate() {
            let color = if k == 2 {
                fg
            } else if failed && k == 0 {
                p.danger
            } else {
                p.text_secondary
            };
            ui.label(&mono, text, Rect::new(x, y + 2.0, w - tk.space.s2, mono.line_height), color, Align::Start, None);
            x += w;
        }
        // Waterfall bar.
        let ww = widths[6] - tk.space.s3;
        let start = n.started.saturating_duration_since(log.started).as_secs_f32() / span;
        let len = (n.elapsed.as_secs_f32() / span).max(0.004);
        let bar = Rect::new(x + start * ww, y + ROW * 0.5 - 3.0, (len * ww).max(2.0), 6.0);
        let color = if failed {
            p.danger
        } else if n.from_cache {
            p.border_strong
        } else {
            p.text_tertiary
        };
        ui.fill(bar, color, tk.radius.full);
    }
    ui.restore_clip(prev);
}

// ---------------------------------------------------------------------------------------
// Page overlay and picker

/// Outlines the hovered or selected element over the page, and runs the picker:
/// while picking, pointing selects instead of reaching the page. `first_action` is
/// where this page's actions start in `actions`, so the picker can withdraw them.
#[allow(clippy::too_many_arguments)]
pub fn page_overlay(
    ui: &mut Ui,
    shell: &mut Shell,
    tab: TabId,
    page: &Page,
    list: &DisplayList,
    frame: Rect,
    scroll: f32,
    actions: &mut Vec<Action>,
    first_action: usize,
) {
    let dt = &mut shell.devtools;
    if !dt.open || shell.browser.workspace().active != Some(tab) {
        return;
    }
    let tk = ui.theme.tokens;
    let p = *ui.theme.p();
    if dt.picking {
        // The page gets no input while picking.
        actions.truncate(first_action);
        ui.cursor = CursorKind::Default;
        if let Some(m) = ui.input.mouse.filter(|m| frame.contains(*m)) {
            let offsets = &shell.element_scroll;
            let off = |s: &oxide_layout::display::Scroller| s.node.and_then(|n| offsets.get(&(tab, n)).copied()).unwrap_or(0.0);
            let node = list.hit_at_scrolled(m.x - frame.x, m.y - frame.y + scroll, &off);
            dt.hovered = node;
            if ui.input.pressed
                && let Some(n) = node
            {
                dt.select(&page.document, n);
                dt.picking = false;
            }
        }
    }
    let Some(node) = dt.hovered.or(dt.selected) else { return };
    let Some(b) = node_box(list, node) else { return };
    let r = Rect::new(frame.x + b.x, frame.y + b.y - scroll, b.w, b.h);
    ui.set_layer(crate::chrome::LAYER_OVERLAY);
    let prev = ui.push_clip(frame);
    ui.quad(Quad::rect(r, p.accent.fade(0.14)).border(tk.size.hairline, p.accent.fade(0.8)));
    // A tag with the size, above the box when there's room.
    if let Some(e) = page.document.element(node) {
        let style = tk.type_.badge;
        let text = format!("{}  {:.0} × {:.0}", e.name, b.w, b.h);
        let w = ui.measure(&style, &text).width + tk.space.s3;
        let ty = if r.y - tk.space.s6 >= frame.y { r.y - tk.space.s6 } else { r.bottom() + tk.space.s1 };
        let tag = Rect::new(r.x.max(frame.x), ty, w.ceil(), tk.space.s5);
        ui.panel(tag, p.bg_elevated, tk.radius.xs, p.border_strong);
        ui.label(&style, &text, tag, p.text_primary, Align::Center, None);
    }
    ui.restore_clip(prev);
    ui.set_layer(crate::chrome::LAYER_BASE);
}

/// Clears the per-frame hover (set again by the tree or the picker while drawing).
pub fn begin_frame(shell: &mut Shell) {
    shell.devtools.hovered = None;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tree_shows_open_nodes_and_skips_whitespace() {
        let doc = oxide_html::parse("<!DOCTYPE html><html><body>\n  <ul id=l><li>one</li><li>two</li></ul>\n</body></html>");
        let find = |name: &str| doc.descendants(Document::ROOT).find(|&n| doc.element(n).is_some_and(|e| &*e.name == name)).unwrap();
        let (html, body, ul) = (find("html"), find("body"), find("ul"));
        let mut open = HashSet::from([html, body]);
        let labels: Vec<String> = tree_rows(&doc, &open).iter().map(|r| node_label(&doc, r.node, open.contains(&r.node))).collect();
        assert_eq!(labels, ["<!DOCTYPE html>", "<html>", "<head>", "<body>", "<ul id=\"l\">…</ul>"]);
        open.insert(ul);
        let rows = tree_rows(&doc, &open);
        assert_eq!(rows.len(), 7, "two <li> rows appear");
        assert_eq!(rows.last().map(|r| r.depth), Some(3));
    }

    #[test]
    fn computed_rows_read_like_css() {
        let doc = oxide_html::parse("<div style='display:flex; color:#ff0000; margin: 4px 8px'></div>");
        let styles = oxide_css::compute_styles(&doc, &[], &oxide_css::StyleContext::default());
        let div = doc.descendants(Document::ROOT).find(|&n| doc.element(n).is_some_and(|e| &*e.name == "div")).unwrap();
        let rows = computed_rows(styles.get(div).unwrap());
        let get = |k: &str| rows.iter().find(|(key, _)| key == k).map(|(_, v)| v.clone()).unwrap();
        assert_eq!(get("display"), "flex");
        assert_eq!(get("color"), "rgb(255, 0, 0)");
        assert_eq!(get("margin"), "4px 8px 4px 8px");
        assert!(rows.iter().any(|(k, _)| k == "justify-content"), "flex containers list flex properties");
    }

    #[test]
    fn console_history_recalls_inputs() {
        let mut dt = DevTools { input: "1 + 1".into(), ..Default::default() };
        assert_eq!(dt.submit().as_deref(), Some("1 + 1"));
        dt.input = "  ".into();
        assert_eq!(dt.submit(), None, "blank input isn't run");
        dt.input = "x".into();
        dt.submit();
        dt.recall(true);
        assert_eq!(dt.input, "x");
        dt.recall(true);
        assert_eq!(dt.input, "1 + 1");
        dt.recall(false);
        dt.recall(false);
        assert_eq!(dt.input, "", "past the newest is an empty line");
    }
}
