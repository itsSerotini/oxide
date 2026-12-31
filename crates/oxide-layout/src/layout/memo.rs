//! Layout that reuses what an earlier one found out.
//!
//! What a box's fragment looks like depends on the box, what is in it, and what
//! [`Ctx::block`] is told: nothing else ([`boxes`](crate::boxes) puts all it needs to
//! know of the document into the box tree). So a [`Layouter`] keeps the last box tree and
//! each box's fragments, with what they were made from. A box that is the same as before,
//! down to the last one inside it, gets its old fragment back when it is laid out under
//! the same conditions; only the boxes around a change are laid out again.
//!
//! What a box does to its surroundings is part of that: the floats it adds, the
//! absolutely positioned boxes it leaves to its containing block, the lines it takes from
//! a `-webkit-line-clamp`.
//!
//! With the environment variable `OXIDE_CHECK_LAYOUT` set, every layout is compared with
//! one from scratch.

use std::collections::HashMap;
use std::sync::Arc;

use oxide_css::Styles;
use oxide_html::{Document, FormState, NodeId};

use super::{Bfc, Ctx, FloatBox, LayoutStats, Piece, lay_out};
use crate::boxes::{Anonymous, BoxKind, ImageSizes, InlineItem, LayoutBox};
use crate::display::Fragment;
use crate::{DisplayList, TextMeasurer};

/// How many fragments a box keeps: containers try more than one size on the boxes in them.
const KEPT: usize = 3;

/// What is known of heights while widths are looked for: that of the containing block
/// (percentages count from it), and the one the box itself is going to be stretched to.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub(super) struct Tall {
    pub around: Option<f32>,
    pub own: Option<f32>,
}

/// How far a `-webkit-line-clamp` box is.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub(super) struct Clamp {
    /// Lines left to show.
    pub left: u32,
    /// Something is known to follow the last of them: it ends in an ellipsis.
    pub more: bool,
    /// Something was left out after it.
    pub skipped: bool,
    /// Where it ends, in the coordinates of the formatting context.
    pub end: f32,
}

/// What [`Ctx::block`] is told about a box, except for its surroundings.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct Given {
    pub cb_w: f32,
    pub cb_h: Option<f32>,
    pub w: Option<f32>,
    pub h: Option<f32>,
    pub absorb_top: bool,
    /// Lines left in the clamped box around it.
    pub clamp: Option<Clamp>,
    /// Which tracks it got from the grid around it, if it is a subgrid (else 0).
    pub sub: u64,
}

/// A fragment, what it was made from, and what making it did.
#[derive(Debug)]
struct Kept {
    given: Given,
    /// Where the box was in its formatting context.
    at: (f32, f32),
    /// The highest place where floats mattered, and the floats that end below it.
    top: f32,
    beside: Vec<FloatBox>,
    /// The floats it added.
    floats: Vec<FloatBox>,
    /// The absolutely positioned boxes it left to others, by their distance from it in
    /// tree order.
    left: Vec<u32>,
    clamp: Option<Clamp>,
    /// The box's number at the time.
    order: u32,
    frag: Fragment,
}

/// What is known of one box.
#[derive(Debug, Default)]
pub(super) struct Memo {
    pub intrinsic: Option<(f32, f32)>,
    /// Which height they were found with, if that counted.
    pub intrinsic_at: Option<Tall>,
    pub pieces: Option<Arc<Vec<Piece>>>,
    kept: Vec<Kept>,
}

/// Marks the state before a box is laid out, for [`Ctx::keep`].
pub(super) struct Before {
    floats: usize,
    top: f32,
    /// How many wait in the last frame, in the one for fixed boxes, and in the first.
    pending: (usize, usize, usize),
}

impl<'t> Ctx<'t, '_> {
    /// The fragment `b` got under the same conditions before, after doing to its
    /// surroundings what laying it out would.
    pub(super) fn recall(&mut self, b: &'t LayoutBox, given: &Given, own_bfc: bool, bfc: &mut Bfc, at: (f32, f32)) -> Option<Fragment> {
        let kept = self.memos[b.order as usize].kept.iter().rev().find(|k| k.given == *given && (own_bfc || k.fits(bfc, at)))?;
        let shift = b.order.wrapping_sub(kept.order);
        let mut frag = kept.frag.clone();
        frag.shift = frag.shift.wrapping_add(shift);
        if !own_bfc {
            bfc.floats.extend_from_slice(&kept.floats);
            bfc.top = bfc.top.min(at.1 + (kept.top - kept.at.1));
            self.clamp = kept.clamp;
            if let (Some(c), Some(was)) = (&mut self.clamp, given.clamp)
                && was.left > 0
            {
                c.end += at.1 - kept.at.1;
            }
        }
        for d in kept.left.clone() {
            let p = self.by_order[(b.order + d) as usize];
            self.abs_frame(p).pending.push(p);
        }
        Some(frag)
    }

    pub(super) fn before(&self, bfc: &mut Bfc) -> Before {
        Before {
            floats: bfc.floats.len(),
            top: std::mem::replace(&mut bfc.top, f32::INFINITY),
            pending: (self.abs[self.abs.len() - 1].pending.len(), self.abs[self.fixed_frame()].pending.len(), self.abs[0].pending.len()),
        }
    }

    /// Keeps the fragment `b` just got.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn keep(
        &mut self,
        b: &'t LayoutBox,
        given: Given,
        own_bfc: bool,
        bfc: &mut Bfc,
        at: (f32, f32),
        was: Before,
        frag: &Fragment,
    ) {
        let top = bfc.top;
        bfc.top = top.min(was.top);
        if self.late {
            return;
        }
        let (last, fixed) = (self.abs.len() - 1, self.fixed_frame());
        let mut left: Vec<u32> = self.abs[last].pending[was.pending.0..].iter().map(|p| p.order - b.order).collect();
        if fixed != last {
            left.extend(self.abs[fixed].pending[was.pending.1..].iter().map(|p| p.order - b.order));
        }
        if last > 0 && fixed > 0 {
            left.extend(self.abs[0].pending[was.pending.2..].iter().map(|p| p.order - b.order));
        }
        let (beside, floats) = if own_bfc {
            Default::default()
        } else {
            (bfc.floats[..was.floats].iter().filter(|f| f.rect.bottom() > top).copied().collect(), bfc.floats[was.floats..].to_vec())
        };
        let kept = &mut self.memos[b.order as usize].kept;
        if kept.len() == KEPT {
            kept.remove(0);
        }
        // (One is large, and most boxes have only one: a `Vec` would take room for four.)
        kept.reserve_exact(1);
        kept.push(Kept { given, at, top, beside, floats, left, clamp: self.clamp, order: b.order, frag: frag.clone() });
    }
}

impl Kept {
    /// Whether the floats around a box at `at` mean the same to it as they did then.
    fn fits(&self, bfc: &Bfc, at: (f32, f32)) -> bool {
        if at == self.at {
            return bfc.floats.iter().filter(|f| f.rect.bottom() > self.top).eq(&self.beside);
        }
        // Elsewhere only a box without any float in or beside it is sure to stay the same.
        let top = at.1 + (self.top - self.at.1) - 0.01;
        self.beside.is_empty() && self.floats.is_empty() && !bfc.floats.iter().any(|f| f.rect.bottom() > top)
    }
}

/// Lays out one page again and again (see the [module](self)).
#[derive(Default)]
pub struct Layouter {
    root: Option<LayoutBox>,
    memos: Vec<Memo>,
    pub(super) anonymous: Anonymous,
    /// The element whose `overflow` the viewport took.
    viewport_overflow: Option<NodeId>,
}

impl Layouter {
    /// Forgets everything. To be called when the page is another one, or when text
    /// measures otherwise (a font has loaded).
    pub fn clear(&mut self) {
        *self = Self::default();
    }

    /// Lays out a styled document like [`layout_document_with`](super::layout_document_with).
    #[allow(clippy::too_many_arguments)]
    pub fn layout(
        &mut self,
        doc: &Document,
        styles: &Styles,
        form: &FormState,
        viewport_w: f32,
        viewport_h: f32,
        m: &mut dyn TextMeasurer,
        sizes: ImageSizes<'_>,
    ) -> (DisplayList, LayoutStats) {
        let out = lay_out(self, doc, styles, form, viewport_w, viewport_h, m, sizes);
        static CHECK: std::sync::LazyLock<bool> = std::sync::LazyLock::new(|| std::env::var_os("OXIDE_CHECK_LAYOUT").is_some());
        if *CHECK {
            let whole = lay_out(&mut Self::default(), doc, styles, form, viewport_w, viewport_h, m, sizes).0;
            if let Some(d) = out.0.difference(&whole) {
                eprintln!("oxide: a layout differs from one from scratch: {d}");
                debug_assert!(false, "a layout differs from one from scratch: {d}");
            }
        }
        out
    }

    /// What is known of the boxes under `root` (numbered, `count` of them) from the
    /// layout before.
    pub(super) fn memos_for(&mut self, root: &LayoutBox, count: usize, viewport_overflow: Option<NodeId>) -> Vec<Memo> {
        let mut memos: Vec<Memo> = Vec::new();
        memos.resize_with(count, Memo::default);
        let mut old = std::mem::take(&mut self.memos);
        if let Some(was) = self.root.take()
            && self.viewport_overflow == viewport_overflow
        {
            compare(&was, root, &mut |from, to| memos[to as usize] = std::mem::take(&mut old[from as usize]));
        }
        self.viewport_overflow = viewport_overflow;
        memos
    }

    /// Keeps a finished layout's boxes and what is known of them.
    pub(super) fn keep(&mut self, root: LayoutBox, mut memos: Vec<Memo>) {
        // Words are many, and only needed where something is laid out again.
        for m in &mut memos {
            m.pieces = None;
        }
        (self.root, self.memos) = (Some(root), memos);
    }
}

/// The inline-level boxes among `b`'s inline content.
fn atomics(b: &LayoutBox) -> Vec<&LayoutBox> {
    let items = if let BoxKind::Inline(items) = &b.kind { items.as_slice() } else { &[] };
    items.iter().filter_map(|i| if let InlineItem::Atomic { lbox, .. } = i { Some(&**lbox) } else { None }).collect()
}

/// Whether two boxes are the same with all that is in them. Calls `same` with the numbers
/// of all pairs of boxes that are.
fn compare(old: &LayoutBox, new: &LayoutBox, same: &mut dyn FnMut(u32, u32)) -> bool {
    let children = compare_lists(&old.children.iter().collect::<Vec<_>>(), &new.children.iter().collect::<Vec<_>>(), same);
    let inline = match (&old.kind, &new.kind) {
        (BoxKind::Inline(_), BoxKind::Inline(_)) => compare_lists(&atomics(old), &atomics(new), same),
        _ => true,
    };
    let all = children && inline && old.is_like(new);
    if all {
        same(old.order, new.order);
    }
    all
}

/// Compares the boxes of two lists that belong together: from both ends, and in between
/// those of the same elements.
fn compare_lists(old: &[&LayoutBox], new: &[&LayoutBox], same: &mut dyn FnMut(u32, u32)) -> bool {
    let mut all = old.len() == new.len();
    let start = old.iter().zip(new).take_while(|(a, b)| a.node == b.node).count();
    let (rest_old, rest_new) = (&old[start..], &new[start..]);
    let end = rest_old.iter().rev().zip(rest_new.iter().rev()).take_while(|(a, b)| a.node == b.node).count();
    let (mid_old, end_old) = rest_old.split_at(rest_old.len() - end);
    let (mid_new, end_new) = rest_new.split_at(rest_new.len() - end);
    for (a, b) in old[..start].iter().zip(&new[..start]).chain(end_old.iter().zip(end_new)) {
        all &= compare(a, b, same);
    }
    if !mid_old.is_empty() && !mid_new.is_empty() {
        let mut by_node: HashMap<NodeId, &LayoutBox> = mid_old.iter().filter_map(|b| Some((b.node?, *b))).collect();
        for b in mid_new {
            if let Some(a) = b.node.and_then(|n| by_node.remove(&n)) {
                compare(a, b, same);
            }
        }
    }
    all && mid_old.is_empty() && mid_new.is_empty()
}

#[cfg(test)]
mod tests {
    use oxide_css::media::MediaContext;
    use oxide_css::{StyleContext, compute_styles, parse_stylesheet};

    use super::*;
    use crate::FixedMeasurer;

    /// Enough randomness for a test (xorshift).
    struct Random(u64);

    impl Random {
        fn below(&mut self, n: usize) -> usize {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 >> 20) as usize % n
        }

        fn of<'a>(&mut self, from: &[&'a str]) -> &'a str {
            from[self.below(from.len())]
        }
    }

    const TAGS: &[&str] =
        &["div", "div", "div", "p", "span", "span", "b", "li", "ol", "table", "tr", "td", "img", "input", "button", "textarea"];
    const STYLES: &[&str] = &[
        "float:left",
        "float:left;width:60px;height:50px",
        "float:right;width:30%",
        "clear:both",
        "clear:left",
        "position:absolute",
        "position:absolute;left:5px;bottom:3px",
        "position:fixed",
        "position:fixed;right:0;top:10%",
        "position:relative",
        "position:sticky;top:0",
        "position:relative;z-index:2;left:4px",
        "z-index:-1;position:absolute;width:50%;height:50%",
        "display:flex",
        "display:flex;height:120px",
        "display:flex;flex-direction:column",
        "display:flex;flex-wrap:wrap;gap:3px",
        "display:flex;min-height:90px;align-items:center",
        "flex:1",
        "display:grid;grid-template-columns:1fr 2fr",
        "display:grid;grid-template:auto 1fr / repeat(3,auto);gap:4px",
        "display:grid;grid:subgrid / subgrid;grid-area:span 2 / span 2",
        "display:grid;grid-template-rows:subgrid;grid-row:span 3;padding:3px",
        "grid-column:span 2",
        "columns:2;column-rule:1px solid",
        "columns:60px;gap:5px;height:90px",
        "position:absolute;grid-area:1 / 2 / 2 / span 1;right:0",
        "column-span:all;padding:2px",
        "break-inside:avoid;border:2px solid;background:lime",
        "min-width:min-content",
        "max-width:max-content",
        "display:inline-block",
        "display:inline-block;width:40px;height:20px",
        "display:inline-flex",
        "display:block",
        "display:none",
        "display:contents",
        "display:flow-root",
        "display:table-cell",
        "display:list-item",
        "overflow:hidden",
        "overflow:auto;height:40px",
        "height:50%",
        "height:80px",
        "min-height:100%",
        "width:70%",
        "width:100px",
        "max-width:80px",
        "margin:10px",
        "margin:-8px 0",
        "margin-top:-30px",
        "margin:0 auto;width:50px",
        "padding:5px",
        "padding:3%",
        "border:1px solid",
        "text-align:center",
        "text-align:-webkit-center",
        "white-space:nowrap",
        "white-space:pre",
        "font-size:20px",
        "line-height:30px",
        "color:red",
        "opacity:0.5",
        "display:-webkit-box;-webkit-box-orient:vertical;-webkit-line-clamp:2;overflow:hidden",
        "transform:translate(5px,10%)",
        "transform:rotate(30deg)",
        "rotate:90deg;scale:-1 1",
        "position:fixed;top:5px",
        "text-indent:10px",
        "vertical-align:middle",
        "vertical-align:super",
        "vertical-align:-3px",
        "vertical-align:bottom",
        "position:relative;left:4px;opacity:0.6",
        "text-wrap:balance",
        "overflow-wrap:anywhere",
        "display:flex;flex-direction:column-reverse",
        "display:flex;flex-wrap:wrap-reverse;align-items:baseline",
        "display:flex;flex-flow:column wrap;height:60px",
        "margin:auto",
        "list-style:decimal inside",
        "display:list-item;list-style:upper-roman",
        "width:min-content",
        "overflow:hidden;text-overflow:ellipsis;white-space:nowrap;width:50px",
        "background:blue",
        "visibility:hidden",
        "container-type:inline-size",
        "container-type:size;height:30px",
    ];
    const WORDS: &[&str] =
        &["a", "some words here", "one two three four five six seven eight nine ten", " ", "averyveryverylongwordthatisalone", "x\ny z"];

    fn change(r: &mut Random, doc: &mut Document, form: &mut FormState) {
        let all: Vec<NodeId> =
            doc.descendants(Document::ROOT).filter(|n| doc.element(*n).is_some_and(|e| !matches!(&*e.name, "html" | "head"))).collect();
        let at = all[r.below(all.len())];
        match r.below(12) {
            0..=4 => {
                let n = doc.create_element(r.of(TAGS));
                if r.below(3) > 0 {
                    doc.set_text_content(n, r.of(WORDS));
                }
                if r.below(2) > 0 {
                    doc.set_attr(n, "style", r.of(STYLES));
                }
                let kids: Vec<NodeId> = doc.children(at).collect();
                let before = kids.get(r.below(kids.len() + 1)).copied();
                doc.insert_before(at, n, before);
            }
            5 | 6 => {
                let style = format!("{};{}", r.of(STYLES), if r.below(2) > 0 { r.of(STYLES) } else { "" });
                let at = if r.below(10) == 0 { doc.document_element().unwrap() } else { at };
                doc.set_attr(at, "style", &style);
            }
            7 => doc.set_attr(at, r.of(&["value", "start", "colspan", "rowspan", "href", "width"]), r.of(&["1", "2", "30"])),
            8 => {
                let texts: Vec<NodeId> = doc.descendants(Document::ROOT).filter(|n| doc.node(*n).text().is_some()).collect();
                if !texts.is_empty() {
                    doc.set_data(texts[r.below(texts.len())], r.of(WORDS));
                }
            }
            9 => {
                *form = FormState { focus: Some(at), caret: r.below(3), anchor: Some(r.below(3)), ..Default::default() };
                form.values.insert(at, r.of(WORDS).to_owned());
            }
            _ if doc.element(at).is_some_and(|e| &*e.name == "body") => {}
            10 => doc.detach(at),
            _ => {
                let to = all[r.below(all.len())];
                if to != at && !doc.ancestors(to).any(|a| a == at) {
                    doc.insert_before(to, at, None);
                }
            }
        }
    }

    /// Many small changes to small pages, each laid out from what was known and from
    /// scratch. `OXIDE_SEEDS` tries more pages.
    #[test]
    fn laying_out_again_is_like_laying_out_from_scratch() {
        let seeds = std::env::var("OXIDE_SEEDS").ok().and_then(|s| s.parse().ok()).unwrap_or(150u64);
        let sheet = parse_stylesheet("li{display:list-item} table{display:table} tr{display:table-row} td{display:table-cell}");
        let threads = 6;
        let run = |t: u64| {
            for seed in (1..=seeds).filter(|s| s % threads == t) {
                let mut r = Random(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15));
                let mut doc = oxide_html::parse("<!DOCTYPE html><body><div>text</div></body>");
                let mut form = FormState::default();
                let mut width = 300.0;
                let mut known = Layouter::default();
                for step in 0..60 {
                    for _ in 0..=r.below(3) {
                        change(&mut r, &mut doc, &mut form);
                    }
                    if r.below(20) == 0 {
                        width = [200.0, 300.0, 500.0][r.below(3)];
                    }
                    let ctx = StyleContext { media: MediaContext { width, height: 200.0, ..Default::default() }, ..Default::default() };
                    let styles = compute_styles(&doc, &[&sheet], &ctx);
                    let sizes = |p: crate::boxes::Pictured<'_>| match p {
                        crate::boxes::Pictured::Node(n) => n.index().is_multiple_of(2).then_some((40.0, 30.0)),
                        crate::boxes::Pictured::Url(_) => Some((20.0, 10.0)),
                    };
                    let again = known.layout(&doc, &styles, &form, width, 200.0, &mut FixedMeasurer, &sizes).0;
                    let whole = Layouter::default().layout(&doc, &styles, &form, width, 200.0, &mut FixedMeasurer, &sizes).0;
                    if let Some(d) = again.difference(&whole) {
                        panic!("seed {seed}, step {step}: {d}\n{}", doc.serialize(Document::ROOT, false));
                    }
                }
            }
        };
        std::thread::scope(|s| {
            for t in 0..threads {
                std::thread::Builder::new().stack_size(oxide_css::style::STACK_SIZE).spawn_scoped(s, move || run(t)).unwrap();
            }
        });
    }
}
