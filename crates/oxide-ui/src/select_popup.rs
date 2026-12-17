//! The popup of a page's `<select>`: drawn by the chrome over the page (renderers
//! can't draw outside their page), opened by a click on the control or from the keyboard
//! (Space, Enter, F4, Alt+Up/Down while it's focused).
//!
//! The options are read from the page's document when it opens; the choice goes back
//! to the page as `HostMsg::SelectOption`, which selects it and fires `input`/`change`.

use oxide_core::TabId;
use oxide_core::page::Page;
use oxide_gfx::{Quad, Rect};
use oxide_html::{Document, NodeId};

use crate::shell::{Action, Shell};
use crate::ui::{Align, Ui, id};

/// One row: an option, or an `<optgroup>` heading.
#[derive(Debug, Clone, PartialEq)]
pub struct Row {
    pub label: String,
    pub heading: bool,
    pub disabled: bool,
    pub selected: bool,
    /// The option's index among all the select's options (headings: unused).
    pub index: usize,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SelectPopup {
    pub tab: TabId,
    pub node: NodeId,
    pub rows: Vec<Row>,
    /// The highlighted row (pointer or keyboard).
    pub hover: Option<usize>,
    scroll: f32,
}

fn label_of(doc: &Document, n: NodeId) -> String {
    let e = doc.element(n);
    let text = doc.text_content(n).split_whitespace().collect::<Vec<_>>().join(" ");
    if text.is_empty() { e.and_then(|e| e.attr("label")).unwrap_or("").to_string() } else { text }
}

/// The popup for `node` of `page`, or `None` if it isn't an enabled single-choice
/// `<select>` with options.
pub fn open(page: &Page, tab: TabId, node: NodeId) -> Option<SelectPopup> {
    let doc = &page.document;
    let e = doc.element(node)?;
    if &*e.name != "select" || e.attr("disabled").is_some() || e.attr("multiple").is_some() {
        return None;
    }
    let mut rows = Vec::new();
    let mut index = 0;
    for n in doc.descendants(node) {
        let Some(c) = doc.element(n) else { continue };
        match &*c.name {
            "optgroup" => rows.push(Row {
                label: c.attr("label").unwrap_or("").to_string(),
                heading: true,
                disabled: true,
                selected: false,
                index: 0,
            }),
            "option" => {
                let group_off = doc
                    .parent_element(n)
                    .and_then(|p| doc.element(p))
                    .is_some_and(|p| &*p.name == "optgroup" && p.attr("disabled").is_some());
                rows.push(Row {
                    label: label_of(doc, n),
                    heading: false,
                    disabled: c.attr("disabled").is_some() || group_off,
                    selected: c.attr("selected").is_some(),
                    index,
                });
                index += 1;
            }
            _ => {}
        }
    }
    if index == 0 {
        return None;
    }
    // With nothing marked selected, the first option is the one shown.
    if !rows.iter().any(|r| r.selected)
        && let Some(r) = rows.iter_mut().find(|r| !r.heading)
    {
        r.selected = true;
    }
    let hover = rows.iter().position(|r| r.selected);
    Some(SelectPopup { tab, node, rows, hover, scroll: 0.0 })
}

impl SelectPopup {
    /// Moves the highlight to the next (`dir` 1) or previous (-1) option that can be
    /// chosen.
    pub fn step(&mut self, dir: i32) {
        let n = self.rows.len() as i32;
        let mut i = self.hover.map_or(if dir > 0 { -1 } else { n }, |h| h as i32);
        loop {
            i += dir;
            if i < 0 || i >= n {
                return;
            }
            let r = &self.rows[i as usize];
            if !r.heading && !r.disabled {
                self.hover = Some(i as usize);
                return;
            }
        }
    }

    /// The highlighted option's action, if it can be chosen.
    pub fn choose(&self) -> Option<Action> {
        let r = self.rows.get(self.hover?)?;
        (!r.heading && !r.disabled).then_some(Action::SelectOption { tab: self.tab, node: self.node, index: r.index })
    }
}

/// The select's box on screen, from the page's last layout and where it was drawn.
fn anchor(shell: &Shell, tab: TabId, node: NodeId) -> Option<Rect> {
    let (frame, scroll) = *shell.views.get(&tab)?;
    let list = &shell.layouts.get(&tab)?.list;
    let mut r: Option<oxide_layout::Rect> = None;
    for (h, n) in &list.hits {
        if *n == node {
            r = Some(match r {
                None => *h,
                Some(u) => {
                    let (x0, y0) = (u.x.min(h.x), u.y.min(h.y));
                    oxide_layout::Rect::new(x0, y0, (u.x + u.w).max(h.x + h.w) - x0, (u.y + u.h).max(h.y + h.h) - y0)
                }
            });
        }
    }
    let r = r?;
    Some(Rect::new(frame.x + r.x, frame.y + r.y - scroll, r.w, r.h))
}

pub fn draw(ui: &mut Ui, shell: &mut Shell, w: f32, h: f32, actions: &mut Vec<Action>) {
    let Some(popup) = shell.select.as_ref() else { return };
    // The page went away (navigated, switched, hidden): so does its popup.
    let Some(anchor) = anchor(shell, popup.tab, popup.node) else {
        actions.push(Action::CloseSelect);
        return;
    };
    let tk = ui.theme.tokens;
    let p = *ui.theme.p();
    let style = tk.type_.body;
    let row_h = tk.size.palette_row - tk.space.s2;
    let pad = tk.space.s1;
    let widest = popup.rows.iter().map(|r| ui.measure(&style, &r.label).width).fold(0.0f32, f32::max);
    let pw = (widest + tk.space.s6 * 2.0).max(anchor.w).min(w - tk.space.s4).ceil();
    let content_h = popup.rows.len() as f32 * row_h;
    let ph = (content_h + 2.0 * pad).min(row_h * 12.0 + 2.0 * pad);
    // Below the control if it fits, else above it.
    let below = anchor.bottom() + 2.0;
    let y = if below + ph <= h || anchor.y - ph - 2.0 < 0.0 { below.min(h - ph).max(0.0) } else { anchor.y - ph - 2.0 };
    let x = anchor.x.min(w - pw).max(0.0);
    let panel = Rect::new(x.round(), y.round(), pw, ph);

    // Clicks outside close it (the page underneath gets nothing).
    let full = Rect::new(0.0, 0.0, w, h);
    if ui.block(id("select.scrim"), full).clicked {
        actions.push(Action::CloseSelect);
    }
    ui.quad(Quad::shadow(panel.translate(0.0, 6.0), tk.radius.md, 16.0, p.shadow));
    ui.panel(panel, p.bg_elevated, tk.radius.md, p.border_strong);
    let over_panel = ui.block(id("select.panel"), panel).hovered;

    let popup = shell.select.as_mut().expect("checked above");
    let max_scroll = (content_h + 2.0 * pad - ph).max(0.0);
    if over_panel {
        popup.scroll = (popup.scroll + ui.input.scroll).clamp(0.0, max_scroll);
    }
    // Keep the keyboard highlight in view.
    if let Some(hv) = popup.hover {
        let top = hv as f32 * row_h;
        let view = ph - 2.0 * pad;
        if top < popup.scroll {
            popup.scroll = top;
        } else if top + row_h > popup.scroll + view {
            popup.scroll = (top + row_h - view).min(max_scroll);
        }
    }
    let prev = ui.push_clip(panel.inset(pad));
    let mut new_hover = popup.hover;
    let mut chosen = None;
    for (i, r) in popup.rows.iter().enumerate() {
        let ry = panel.y + pad + i as f32 * row_h - popup.scroll;
        if ry + row_h < panel.y || ry > panel.bottom() {
            continue;
        }
        let rr = Rect::new(panel.x + pad, ry, panel.w - 2.0 * pad, row_h);
        let resp = ui.interact(id(("select.row", i)), rr, false);
        let usable = !r.heading && !r.disabled;
        if resp.hovered && usable && ui.input.mouse_moved {
            new_hover = Some(i);
        }
        if new_hover == Some(i) && usable {
            ui.fill(rr, p.bg_hover, tk.radius.sm);
        }
        if resp.clicked && usable {
            chosen = Some(Action::SelectOption { tab: popup.tab, node: popup.node, index: r.index });
        }
        let indent = if r.heading { tk.space.s3 } else { tk.space.s6 };
        let color = if r.heading {
            p.text_secondary
        } else if r.disabled {
            p.text_tertiary
        } else if r.selected {
            p.accent
        } else {
            p.text_primary
        };
        let text_style = if r.heading { tk.type_.label } else { style };
        ui.label(&text_style, &r.label, Rect::new(rr.x + indent, rr.y, rr.w - indent - tk.space.s2, row_h), color, Align::Start, None);
        if r.selected && !r.heading {
            // The current choice: a small accent dot before it.
            let d = tk.space.s1 + 2.0;
            ui.fill(Rect::new(rr.x + tk.space.s2, rr.center().y - d / 2.0, d, d), p.accent, d / 2.0);
        }
    }
    ui.restore_clip(prev);
    popup.hover = new_hover;
    if let Some(a) = chosen {
        actions.push(a);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn options_groups_and_stepping() {
        let url = oxide_net::Url::parse(
            "data:text/html,<select id=s><optgroup label=Fruit><option>Apple<option disabled>Pear</optgroup>\
             <optgroup label=Veg disabled><option>Kale</optgroup><option selected>Rice</select>",
        )
        .unwrap();
        let page = oxide_core::page::load_blocking(url, oxide_css::media::MediaContext::default()).unwrap();
        let s =
            page.document.descendants(Document::ROOT).find(|&n| page.document.element(n).is_some_and(|e| &*e.name == "select")).unwrap();
        let mut pop = open(&page, TabId(1), s).unwrap();
        let labels: Vec<(&str, bool, bool)> = pop.rows.iter().map(|r| (r.label.as_str(), r.heading, r.disabled)).collect();
        assert_eq!(
            labels,
            [
                ("Fruit", true, true),
                ("Apple", false, false),
                ("Pear", false, true),
                ("Veg", true, true),
                ("Kale", false, true),
                ("Rice", false, false)
            ]
        );
        assert_eq!(pop.hover, Some(5), "the selected option is highlighted");
        pop.step(-1);
        assert_eq!(pop.hover, Some(1), "disabled options and headings are skipped");
        pop.step(-1);
        assert_eq!(pop.hover, Some(1), "the first usable option stops the highlight");
        assert_eq!(pop.choose(), Some(Action::SelectOption { tab: TabId(1), node: s, index: 0 }));
    }
}
