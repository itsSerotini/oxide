//! Styles that go by what controls and popovers are.

use oxide_html::checked::flag;
use oxide_html::{Document, NodeId};

use super::*;
use crate::parse_stylesheet;

fn find(d: &Document, id: &str) -> NodeId {
    d.descendants(Document::ROOT).find(|&n| d.element(n).is_some_and(|e| e.id.as_deref() == Some(id))).unwrap()
}

fn style(d: &Document, css: &str, modals: &[NodeId]) -> Styles {
    let mut ctx = StyleContext::default();
    for (slot, n) in ctx.state.modals.iter_mut().zip(modals) {
        *slot = Some(*n);
    }
    compute_styles(d, &[&parse_stylesheet(css)], &ctx)
}

#[test]
fn flags_decide_what_controls_match() {
    let mut d = oxide_html::parse(
        "<form id=f><input id=i required><input id=r type=range><input id=h type=hidden><input id=x disabled></form><p id=p>",
    );
    let css = ":invalid { z-index: 1 } :valid { z-index: 2 } :user-invalid { order: 1 } :in-range { order: 2 } :out-of-range { order: 3 } :target { order: 4 }";
    let (i, r, p) = (find(&d, "i"), find(&d, "r"), find(&d, "p"));
    let z = |s: &Styles, d: &Document, id: &str| s.get(find(d, id)).unwrap().z_index;
    d.set_flag(i, flag::INVALID, true);
    let s = style(&d, css, &[]);
    assert_eq!(["f", "i", "r", "h", "x", "p"].map(|id| z(&s, &d, id)), [Some(2), Some(1), Some(2), None, None, None]);
    assert_eq!((s.get(i).unwrap().order, s.get(r).unwrap().order), (0, 2));
    d.set_flag(i, flag::TRIED, true);
    d.set_flag(r, flag::OUT_OF_RANGE, true);
    d.set_flag(p, flag::TARGET, true);
    let s = style(&d, css, &[]);
    assert_eq!([i, r, p].map(|n| s.get(n).unwrap().order), [1, 3, 4]);
}

#[test]
fn popovers_show_in_front_and_block_nothing() {
    let mut d = oxide_html::parse("<div id=p popover>x</div><dialog id=d>y</dialog>");
    let (p, dialog) = (find(&d, "p"), find(&d, "d"));
    assert_eq!(style(&d, "", &[]).get(p).unwrap().display, Display::None);
    d.set_flag(p, flag::POPOVER, true);
    d.set_attr(dialog, "open", "");
    let s = style(&d, ":modal { z-index: 7 } ::backdrop { background-color: red; pointer-events: auto }", &[dialog, p]);
    let shown = s.get(p).unwrap();
    assert_eq!((shown.display, shown.position, shown.top_layer, shown.z_index), (Display::Block, Position::Fixed, 2, None));
    assert_eq!(s.get(dialog).unwrap().z_index, Some(7));
    let backdrop = s.backdrop(p).unwrap();
    assert_eq!(
        (backdrop.pointer_events, backdrop.background_color),
        (PointerEvents::None, crate::values::ColorValue::Rgba(crate::values::Rgba::TRANSPARENT))
    );
    assert_eq!(s.backdrop(dialog).unwrap().pointer_events, PointerEvents::Auto);
}

#[test]
fn inert_parts_are_out_of_the_pointers_reach() {
    let d = oxide_html::parse("<div inert><a id=a style='pointer-events: auto'>x</a></div><a id=b>y</a>");
    let s = style(&d, "a { pointer-events: auto !important }", &[]);
    assert_eq!(s.get(find(&d, "a")).unwrap().pointer_events, PointerEvents::None);
    assert_eq!(s.get(find(&d, "b")).unwrap().pointer_events, PointerEvents::Auto);
}
