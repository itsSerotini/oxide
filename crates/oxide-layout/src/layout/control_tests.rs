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

/// As in other browsers.
#[test]
fn fields_in_percent_give_way_in_rows() {
    let row = |field: &str| {
        let (doc, l) = lay(&format!(
            "<div style='display:flex;width:180px'><i style='width:36px;flex:none'></i>{field}<i style='width:36px;flex:none'></i></div>"
        ));
        let field = doc.children(doc.find_element("div").unwrap()).nth(1).unwrap();
        l.geometry.box_of(field, &crate::Scrolled::NOT).unwrap().w
    };
    let w = "style='width:100%;box-sizing:border-box'";
    for field in ["<input W>", "<textarea W></textarea>", "<select W><option>long long long long long long</select>"] {
        assert_eq!(row(&field.replace('W', w)), 108.0, "{field}");
    }
    assert!(row("<input style='flex:1'>") > 108.0);
}

/// The hint has letters of its own, and stays in the middle of a field that is stretched.
#[test]
fn hints_are_in_the_middle_with_their_own_letters() {
    let doc = oxide_html::parse("<body style='margin:0'><div style='display:flex;height:50px'><input placeholder=hint></div>");
    let css = "input{border:0;padding:0;font:20px/20px a}input::placeholder{font-size:10px;line-height:10px;font-style:italic}";
    let styles = compute_styles(&doc, &[&parse_stylesheet(css)], &StyleContext::default());
    let l = layout_document(&doc, &styles, 400.0, 300.0, &mut FixedMeasurer, &|_| None).0;
    let hint = l.items.iter().find_map(|i| if let PaintItem::Text { y, font, .. } = i { Some((*y, font.size, font.italic)) } else { None });
    assert_eq!(hint, Some((20.0, 10.0, true)));
}

#[test]
fn gauges_show_how_far_things_are() {
    let green = Rgba::rgb(0x107c10);
    let (_, l) = lay("<progress value=30 max=100 style='width:200px'>text</progress>");
    assert_eq!(rects(&l, ACCENT)[0].w.round(), 60.0);
    assert!(texts(&l).is_empty());
    let (_, l) = lay("<progress style='width:200px'></progress>");
    assert_eq!(rects(&l, ACCENT).len(), 1);
    let (_, l) = lay("<meter value=6 max=10 style='width:100px'></meter><meter value=1 low=3 high=6 optimum=9 max=10></meter>");
    assert_eq!(rects(&l, green).iter().map(|r| r.w.round()).collect::<Vec<_>>(), [60.0]);
    assert_eq!(rects(&l, Rgba::rgb(0xd83b01)).len(), 1);
}

#[test]
fn what_is_in_closed_details_is_not_shown() {
    let shown = |html: &str| texts(&lay(html).1).join("|");
    let body = "a<summary>S</summary><p style='display:flex'>b</p>";
    assert_eq!(shown(&format!("<details>{body}</details>")), "\u{25b8}|S");
    assert_eq!(shown(&format!("<details open>{body}</details>")), "\u{25be}|S|a|b");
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
