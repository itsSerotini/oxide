//! Sliders, colours, files, dates and list boxes.

use oxide_css::values::Rgba;
use oxide_css::{StyleContext, compute_styles, parse_stylesheet};
use oxide_html::Document;

use crate::display::{DisplayList, PaintItem};
use crate::{FixedMeasurer, layout_document};

fn lay(html: &str) -> (Document, DisplayList) {
    let doc = oxide_html::parse(&format!("<!doctype html><style>body {{ margin: 0 }}</style>{html}"));
    let css = parse_stylesheet("body { margin: 0 }");
    let styles = compute_styles(&doc, &[&css], &StyleContext::default());
    let list = layout_document(&doc, &styles, 400.0, 300.0, &mut FixedMeasurer, &|_| None).0;
    (doc, list)
}

const ACCENT: Rgba = Rgba::rgb(0xD96B43);

fn rects(l: &DisplayList, color: Rgba) -> Vec<crate::Rect> {
    l.items
        .iter()
        .filter_map(|i| if let PaintItem::Rect { rect, color: c, .. } = i { (*c == color).then_some(*rect) } else { None })
        .collect()
}

fn texts(l: &DisplayList) -> Vec<String> {
    l.items.iter().filter_map(|i| if let PaintItem::Text { text, .. } = i { Some(text.clone()) } else { None }).collect()
}

#[test]
fn a_sliders_thumb_is_where_its_value_is() {
    for (value, x) in [("0", 2.0), ("50", 58.5), ("100", 115.0), ("junk", 58.5)] {
        let (_, l) = lay(&format!("<input type=range value={value}>"));
        let r = rects(&l, ACCENT);
        assert_eq!((r[1].x, r[1].w, r[1].h), (x, 16.0, 16.0), "{value}");
    }
}

#[test]
fn colours_and_files_show_what_is_chosen() {
    let (_, l) = lay("<input type=color value=#123456>");
    assert_eq!(rects(&l, Rgba::rgb(0x123456)).len(), 1);
    let (_, l) = lay("<input type=file><input type=file multiple>");
    assert_eq!(texts(&l), ["Choose file", "No file chosen", "Choose files", "No file chosen"]);
}

#[test]
fn dates_have_a_sign_and_drop_downs_can_be_empty() {
    let plain = lay("<input>").1.items.len();
    assert!(lay("<input type=date>").1.items.len() > plain + 3);
    let mut doc = oxide_html::parse("<select><option>a</select>");
    let select = doc.find_element("select").unwrap();
    let shown = |d: &Document| {
        let styles = compute_styles(d, &[], &StyleContext::default());
        texts(&layout_document(d, &styles, 400.0, 300.0, &mut FixedMeasurer, &|_| None).0).join("")
    };
    assert!(shown(&doc).contains('a'));
    doc.set_flag(select, oxide_html::checked::flag::UNCHOSEN, true);
    assert!(!shown(&doc).contains('a'));
}

#[test]
fn list_boxes_show_their_options_as_lines() {
    let options: String = (0..20).map(|i| format!("<option{}>o{i}</option>", if i == 1 { " selected" } else { "" })).collect();
    let (doc, l) = lay(&format!("<select multiple size=5>{options}</select>"));
    let boxes = l.geometry.element_boxes();
    let select = boxes[&doc.find_element("select").unwrap()].rect;
    let option = boxes[&doc.find_element("option").unwrap()].rect;
    // Five lines of 1.2em + 2px, and the borders.
    assert!((select.h - (5.0 * (1.2 * 13.333 + 2.0) + 4.0)).abs() < 0.1, "{select:?}");
    assert!((option.h * 5.0 - (select.h - 4.0)).abs() < 0.1, "{option:?}");
    assert_eq!(rects(&l, Rgba::rgb(0xCECECE)).len(), 1);
    // Whatever size a page asks for.
    let (doc, l) = lay("<select size=4000000000><option>a</select>");
    assert!(l.geometry.element_boxes()[&doc.find_element("select").unwrap()].rect.h < 20_000.0);
}
