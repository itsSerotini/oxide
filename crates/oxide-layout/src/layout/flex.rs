//! Flexbox (CSS Flexible Box Layout Module Level 1).

use std::ops::Range;

use oxide_css::style::{Alignment, FlexDirection, FlexWrap};

use super::*;

/// An item on its line.
struct Item<'t> {
    b: &'t LayoutBox,
    mg: Margins,
    f: Fragment,
}

/// The items that go side by side, how much room they take across, and where their common
/// baseline is in it.
struct Line {
    items: Range<usize>,
    cross: f32,
    baseline: Option<f32>,
}

fn align_of(c: &LayoutBox, s: &ComputedStyle) -> Alignment {
    match c.style.align_self {
        Alignment::Auto => s.align_items,
        a => a,
    }
}

/// How high the only line of a row with this style makes an item, if that is known.
pub(super) fn stretched_to(c: &LayoutBox, s: &ComputedStyle, mg: &Margins, content_w: f32, height: Option<f32>) -> Option<f32> {
    let h = height.filter(|_| s.flex_wrap == FlexWrap::Nowrap && stretches(c, s, mg))?;
    Some(clamp_height(&c.style, h - mg.t - mg.b, content_w, height))
}

/// Whether an item of a row is made as high as its line.
fn stretches(c: &LayoutBox, s: &ComputedStyle, mg: &Margins) -> bool {
    matches!(align_of(c, s), Alignment::Normal | Alignment::Stretch) && c.style.height.is_auto() && !mg.auto_t && !mg.auto_b
}

/// `justify-content` along the direction the items run in.
fn along(justify: Alignment, reverse: bool) -> Alignment {
    match justify {
        Alignment::Start | Alignment::Left if reverse => Alignment::FlexEnd,
        Alignment::End | Alignment::Right if reverse => Alignment::FlexStart,
        j => j,
    }
}

/// Where in `spare` room something aligned like this begins. `flip`: from the other side.
fn aligned(align: Alignment, spare: f32, flip: bool) -> f32 {
    match align {
        Alignment::Center => spare / 2.0,
        Alignment::End | Alignment::SelfEnd => spare,
        Alignment::FlexEnd => {
            if flip {
                0.0
            } else {
                spare
            }
        }
        Alignment::Start | Alignment::SelfStart => 0.0,
        _ if flip => spare,
        _ => 0.0,
    }
}

/// How `free` space goes among `n` lines: before the first, between two, and into each.
fn among_lines(content: Alignment, free: f32, n: usize) -> (f32, f32, f32) {
    match content {
        Alignment::Normal | Alignment::Stretch => (0.0, 0.0, free.max(0.0) / n.max(1) as f32),
        a => {
            let (before, between) = distribute(a, free, n);
            (before, between, 0.0)
        }
    }
}

/// What each `auto` margin among `autos` gets, and what is left for the alignment.
fn auto_margins(free: f32, autos: usize) -> (f32, f32) {
    if autos > 0 && free > 0.0 { (free / autos as f32, 0.0) } else { (0.0, free) }
}

/// Which items go on which line, by their sizes (with margins) along it.
fn break_lines(sizes: &[f32], gap: f32, room: Option<f32>) -> Vec<Range<usize>> {
    let mut lines = Vec::new();
    let (mut start, mut used) = (0, 0.0);
    for (k, size) in sizes.iter().enumerate() {
        if room.is_some_and(|room| k > start && used + gap + size > room + 0.01) {
            lines.push(start..k);
            (start, used) = (k, 0.0);
        }
        used += if k > start { gap } else { 0.0 } + size;
    }
    if start < sizes.len() {
        lines.push(start..sizes.len());
    }
    lines
}

impl<'t> Ctx<'t, '_> {
    pub(super) fn flex(&mut self, b: &'t LayoutBox, content_w: f32, spec_h: Option<f32>, off: (f32, f32), frag: &mut Fragment) -> f32 {
        let mut items: Vec<&'t LayoutBox> = b.children.iter().filter(|c| !c.is_out_of_flow()).collect();
        items.sort_by_key(|c| c.style.order);
        if matches!(b.style.flex_direction, FlexDirection::Row | FlexDirection::RowReverse) {
            self.flex_row(b, items, content_w, spec_h, off, frag)
        } else {
            self.flex_column(b, items, content_w, spec_h, off, frag)
        }
    }

    fn flex_row(
        &mut self,
        b: &'t LayoutBox,
        items: Vec<&'t LayoutBox>,
        content_w: f32,
        spec_h: Option<f32>,
        off: (f32, f32),
        frag: &mut Fragment,
    ) -> f32 {
        let s = &*b.style;
        let reverse = s.flex_direction == FlexDirection::RowReverse;
        let (col_gap, row_gap) = (gap(s.column_gap).resolve(content_w), gap(s.row_gap).resolve(spec_h.unwrap_or(0.0)));
        let wrap = s.flex_wrap != FlexWrap::Nowrap;
        let flip = s.flex_wrap == FlexWrap::WrapReverse;
        let stretches = |c: &LayoutBox, mg: &Margins| stretches(c, s, mg);

        let mut mgs: Vec<Margins> = Vec::with_capacity(items.len());
        let mut flexible: Vec<Flexible> = Vec::with_capacity(items.len());
        for &c in &items {
            let mg = margins(&c.style, content_w);
            let known = stretched_to(c, s, &mg, content_w, spec_h);
            let (imin, imax) = self.intrinsic_in(c, Tall { around: spec_h, own: known });
            let by_height = width_by_height(c, content_w, spec_h);
            let base = match self.width_of(c, c.style.flex_basis, content_w) {
                Some(w) => w,
                None => match c.style.width.lp() {
                    Some(w) => border_box_width(&c.style, w, content_w),
                    None if c.style.width == LPA::Content(ContentSize::Fill) => (content_w - mg.l - mg.r).max(0.0),
                    // By its `aspect-ratio`, from the height it has or will be stretched to.
                    None => by_height.or_else(|| width_by_ratio(c, known?, content_w)).unwrap_or(if super::fills(c) {
                        (content_w - mg.l - mg.r).max(0.0)
                    } else {
                        imax
                    }),
                },
            };
            let max = self.width_of(c, c.style.max_width, content_w).unwrap_or(f32::MAX);
            let min = match self.width_of(c, c.style.min_width, content_w) {
                Some(w) => w,
                None if !scrolls(c.style.overflow_x) => {
                    // Automatic minimum size: the smaller of the specified width and the
                    // min-content width of the contents (not the item's own width).
                    let fixed = c.style.width.lp().is_some_and(|w| w.percent == 0.0) || c.style.aspect_ratio.ratio.is_some();
                    let content = if fixed { self.content_intrinsic(c).0 } else { imin };
                    // (A picture's own size counts for no more than its height makes of it.)
                    let content = content.min(by_height.filter(|_| matches!(c.kind, BoxKind::Replaced(_))).unwrap_or(f32::MAX));
                    content.min(c.style.width.lp().map_or(f32::MAX, |w| border_box_width(&c.style, w, content_w))).min(max)
                }
                None => 0.0,
            };
            flexible.push(Flexible { base, min, max: max.max(min), grow: c.style.flex_grow, shrink: c.style.flex_shrink });
            mgs.push(mg);
        }

        let outer: Vec<f32> = flexible.iter().zip(&mgs).map(|(i, mg)| i.base.min(i.max).max(i.min) + mg.l + mg.r).collect();
        let ranges = break_lines(&outer, col_gap, wrap.then_some(content_w));
        // A container without `flex-wrap` has one line, as high as itself; so has one whose
        // only line is stretched.
        let whole = spec_h.filter(|_| ranges.len() == 1 && (!wrap || matches!(s.align_content, Alignment::Normal | Alignment::Stretch)));
        let mut all: Vec<Item<'t>> = Vec::with_capacity(items.len());
        let mut widths: Vec<f32> = Vec::with_capacity(items.len());
        let mut lines: Vec<Line> = Vec::with_capacity(ranges.len());
        for range in ranges {
            let gaps = col_gap * range.len().saturating_sub(1) as f32;
            let around: f32 = mgs[range.clone()].iter().map(|mg| mg.l + mg.r).sum();
            widths.extend(flex_sizes(&flexible[range.clone()], content_w - gaps - around));
            let (mut cross, mut above, mut below) = (0.0f32, None::<f32>, 0.0f32);
            for k in range.clone() {
                let (c, mg) = (items[k], mgs[k]);
                let w = Some(widths[k].max(0.0));
                let f = match whole.filter(|_| takes_height(c) && stretches(c, &mg)) {
                    Some(h) => {
                        let h = clamp_height(&c.style, h - mg.t - mg.b, content_w, spec_h);
                        self.block_at_height(c, (content_w, spec_h), w, h)
                    }
                    None => self.block(c, content_w, spec_h, &mut Bfc::default(), (0.0, 0.0), w, false),
                };
                let outer = f.rect.h + mg.t + mg.b;
                if align_of(c, s) == Alignment::Baseline && !mg.auto_t && !mg.auto_b {
                    let a = mg.t + f.baseline.unwrap_or(f.rect.h);
                    above = Some(above.map_or(a, |x| x.max(a)));
                    below = below.max(outer - a);
                } else {
                    cross = cross.max(outer);
                }
                all.push(Item { b: c, mg, f });
            }
            let cross = whole.unwrap_or(cross.max(above.unwrap_or(0.0) + below));
            lines.push(Line { items: range, cross, baseline: above });
        }

        let used = lines.iter().map(|l| l.cross).sum::<f32>() + row_gap * lines.len().saturating_sub(1) as f32;
        let height = spec_h.unwrap_or(used);
        let (mut y, between, each) = among_lines(s.align_content, height - used, lines.len());
        let mut places: Vec<(f32, f32)> = Vec::with_capacity(all.len());
        for line in &mut lines {
            line.cross += each;
            let top = if flip { height - y - line.cross } else { y };
            let range = line.items.clone();
            for k in range.clone() {
                let it = &mut all[k];
                // (Laid out at this height already.)
                if stretches(it.b, &it.mg) && !(whole.is_some() && takes_height(it.b)) {
                    let h = clamp_height(&it.b.style, line.cross - it.mg.t - it.mg.b, content_w, spec_h);
                    self.set_height(it.b, (content_w, spec_h), Some(widths[k].max(0.0)), &mut it.f, h);
                }
            }
            // Main-axis placement: auto margins first, then justify-content. (Negative when the
            // items overflow: centred ones do so on both sides.)
            let gaps = col_gap * range.len().saturating_sub(1) as f32;
            let free = content_w - gaps - all[range.clone()].iter().map(|i| i.f.rect.w + i.mg.l + i.mg.r).sum::<f32>();
            let autos = all[range.clone()].iter().map(|i| usize::from(i.mg.auto_l) + usize::from(i.mg.auto_r)).sum();
            let (share, free) = auto_margins(free, autos);
            let (mut x, spread) = distribute(along(s.justify_content, reverse), free, range.len());
            for it in &mut all[range] {
                let (mg, r) = (it.mg, it.f.rect);
                let auto = |is: bool| if is { share } else { 0.0 };
                let (before, after) = if reverse {
                    (mg.r + auto(mg.auto_r), mg.l + auto(mg.auto_l))
                } else {
                    (mg.l + auto(mg.auto_l), mg.r + auto(mg.auto_r))
                };
                x += before;
                let spare = line.cross - r.h - mg.t - mg.b;
                let dy = match (mg.auto_t, mg.auto_b) {
                    (true, true) => spare.max(0.0) / 2.0,
                    (true, false) => spare.max(0.0),
                    (false, true) => 0.0,
                    _ => match (align_of(it.b, s), line.baseline) {
                        (Alignment::Baseline, Some(base)) => base - mg.t - it.f.baseline.unwrap_or(r.h),
                        (align, _) => aligned(align, spare, flip),
                    },
                };
                places.push((if reverse { content_w - x - r.w } else { x }, top + mg.t + dy));
                x += r.w + after + col_gap + spread;
            }
            y += line.cross + row_gap + between;
        }
        Self::within_reach(s, &all, &mut places);
        self.put_items(all, places, off, frag);
        height
    }

    /// What runs against the usual way and doesn't fit begins before its container, where
    /// scrolling doesn't get. (Browsers scroll there backwards; here it begins at the edge.)
    fn within_reach(s: &ComputedStyle, all: &[Item<'t>], places: &mut [(f32, f32)]) {
        let wrapped = s.flex_wrap == FlexWrap::WrapReverse;
        let (across, down) = match s.flex_direction {
            FlexDirection::Row => (false, wrapped),
            FlexDirection::RowReverse => (true, wrapped),
            FlexDirection::Column => (wrapped, false),
            FlexDirection::ColumnReverse => (wrapped, true),
        };
        let first = |from: &dyn Fn(&Item<'t>, (f32, f32)) -> f32| all.iter().zip(&*places).map(|(it, p)| from(it, *p)).fold(0.0, f32::min);
        let dx = if across && scrolls(s.overflow_x) { first(&|it, p| p.0 - it.mg.l) } else { 0.0 };
        let dy = if down && scrolls(s.overflow_y) { first(&|it, p| p.1 - it.mg.t) } else { 0.0 };
        places.iter_mut().for_each(|p| *p = (p.0 - dx, p.1 - dy));
    }

    fn flex_column(
        &mut self,
        b: &'t LayoutBox,
        items: Vec<&'t LayoutBox>,
        content_w: f32,
        spec_h: Option<f32>,
        off: (f32, f32),
        frag: &mut Fragment,
    ) -> f32 {
        let s = &*b.style;
        let reverse = s.flex_direction == FlexDirection::ColumnReverse;
        let (col_gap, row_gap) = (gap(s.column_gap).resolve(content_w), gap(s.row_gap).resolve(spec_h.unwrap_or(0.0)));
        let flip = s.flex_wrap == FlexWrap::WrapReverse;
        let stretches = |c: &LayoutBox, mg: &Margins| {
            matches!(align_of(c, s), Alignment::Normal | Alignment::Stretch) && c.style.width.is_auto() && !mg.auto_l && !mg.auto_r
        };
        let mut all: Vec<Item<'t>> = Vec::with_capacity(items.len());
        for c in items {
            let mg = margins(&c.style, content_w);
            let room = (content_w - mg.l - mg.r).max(0.0);
            let w = if stretches(c, &mg) { self.clamp_width(c, room, content_w) } else { self.shrink_to_fit(c, room, (content_w, spec_h)) };
            let f = self.block(c, content_w, spec_h, &mut Bfc::default(), (0.0, 0.0), Some(w), false);
            all.push(Item { b: c, mg, f });
        }
        let flexible = |all: &[Item<'t>]| -> Vec<Flexible> {
            all.iter()
                .map(|it| {
                    let (st, h) = (&it.b.style, it.f.rect.h);
                    let outer = |l: LPA| definite(l, spec_h).map(|h| border_box_height(st, h, content_w));
                    // The automatic minimum is the content's height; an item with a height of
                    // its own keeps that (its content isn't measured apart).
                    let min = outer(st.min_height).unwrap_or(if scrolls(st.overflow_y) { 0.0 } else { h });
                    Flexible {
                        base: outer(st.flex_basis).unwrap_or(h),
                        min,
                        max: outer(st.max_height.map_or(LPA::Auto, LPA::Lp)).unwrap_or(f32::MAX).max(min),
                        grow: st.flex_grow,
                        shrink: st.flex_shrink,
                    }
                })
                .collect()
        };
        let sizes = |all: &[Item<'t>], flexible: &[Flexible]| -> Vec<f32> {
            all.iter().zip(flexible).map(|(it, i)| i.base.min(i.max).max(i.min) + it.mg.t + it.mg.b).collect()
        };
        let mut flex = flexible(&all);
        let room = spec_h.filter(|_| s.flex_wrap != FlexWrap::Nowrap);
        let mut ranges = break_lines(&sizes(&all, &flex), row_gap, room);
        if ranges.len() > 1 {
            // Several columns: each is as wide as what is in it.
            for it in all.iter_mut().filter(|it| stretches(it.b, &it.mg)) {
                let w = self.shrink_to_fit(it.b, (content_w - it.mg.l - it.mg.r).max(0.0), (content_w, spec_h));
                it.f = self.block(it.b, content_w, spec_h, &mut Bfc::default(), (0.0, 0.0), Some(w), false);
            }
            flex = flexible(&all);
            ranges = break_lines(&sizes(&all, &flex), row_gap, room);
        }
        let several = ranges.len() > 1;
        let mut lines: Vec<Line> = Vec::with_capacity(ranges.len());
        for range in ranges {
            if let Some(h) = spec_h {
                let around: f32 = all[range.clone()].iter().map(|it| it.mg.t + it.mg.b).sum();
                let gaps = row_gap * range.len().saturating_sub(1) as f32;
                let sizes = flex_sizes(&flex[range.clone()], h - gaps - around);
                for (it, size) in all[range.clone()].iter_mut().zip(sizes) {
                    let w = it.f.rect.w;
                    self.set_height(it.b, (content_w, spec_h), Some(w), &mut it.f, size);
                }
            } else {
                // Nothing to share: each is what it starts with, within its limits.
                for (it, i) in all[range.clone()].iter_mut().zip(&flex[range.clone()]) {
                    let (w, size) = (it.f.rect.w, i.base.min(i.max).max(i.min));
                    if (it.f.rect.h - size).abs() >= 0.5 {
                        self.set_height(it.b, (content_w, spec_h), Some(w), &mut it.f, size);
                    }
                }
            }
            let widest = all[range.clone()].iter().map(|it| it.f.rect.w + it.mg.l + it.mg.r).fold(0.0, f32::max);
            lines.push(Line { items: range, cross: if several { widest } else { content_w }, baseline: None });
        }

        let used = lines.iter().map(|l| l.cross).sum::<f32>() + col_gap * lines.len().saturating_sub(1) as f32;
        let (mut x, between, each) = among_lines(s.align_content, content_w - used, lines.len());
        let length = |items: &[Item<'t>]| {
            items.iter().map(|it| it.f.rect.h + it.mg.t + it.mg.b).sum::<f32>() + row_gap * items.len().saturating_sub(1) as f32
        };
        let height = spec_h.unwrap_or_else(|| lines.iter().map(|l| length(&all[l.items.clone()])).fold(0.0, f32::max));
        let mut places: Vec<(f32, f32)> = Vec::with_capacity(all.len());
        for line in &mut lines {
            line.cross += each;
            let left = if flip { content_w - x - line.cross } else { x };
            let range = line.items.clone();
            if several && each > 0.0 {
                for it in all[range.clone()].iter_mut().filter(|it| stretches(it.b, &it.mg)) {
                    let (w, h) = (self.clamp_width(it.b, (line.cross - it.mg.l - it.mg.r).max(0.0), content_w), it.f.rect.h);
                    it.f = self.block(it.b, content_w, spec_h, &mut Bfc::default(), (0.0, 0.0), Some(w), false);
                    self.set_height(it.b, (content_w, spec_h), Some(w), &mut it.f, h);
                }
            }
            let autos = all[range.clone()].iter().map(|i| usize::from(i.mg.auto_t) + usize::from(i.mg.auto_b)).sum();
            let (share, free) = auto_margins(height - length(&all[range.clone()]), autos);
            let (mut y, spread) = distribute(along(s.justify_content, reverse), free, range.len());
            for it in &mut all[range] {
                let (mg, r) = (it.mg, it.f.rect);
                let auto = |is: bool| if is { share } else { 0.0 };
                let (before, after) = if reverse {
                    (mg.b + auto(mg.auto_b), mg.t + auto(mg.auto_t))
                } else {
                    (mg.t + auto(mg.auto_t), mg.b + auto(mg.auto_b))
                };
                y += before;
                let spare = line.cross - r.w - mg.l - mg.r;
                let dx = match (mg.auto_l, mg.auto_r) {
                    (true, true) => spare.max(0.0) / 2.0,
                    (true, false) => spare.max(0.0),
                    (false, true) => 0.0,
                    _ => aligned(align_of(it.b, s), spare, flip),
                };
                places.push((left + mg.l + dx, if reverse { height - y - r.h } else { y }));
                y += r.h + after + row_gap + spread;
            }
            x += line.cross + col_gap + between;
        }
        Self::within_reach(s, &all, &mut places);
        self.put_items(all, places, off, frag);
        height
    }

    /// Puts the items where they go in the container. Its baseline is that of the first.
    fn put_items(&mut self, all: Vec<Item<'t>>, places: Vec<(f32, f32)>, off: (f32, f32), frag: &mut Fragment) {
        let mut baseline = frag.baseline;
        let children = &mut frag.inside().children;
        children.reserve(all.len());
        for (it, (x, y)) in all.into_iter().zip(places) {
            let mut f = it.f;
            (f.rect.x, f.rect.y) = (off.0 + x, off.1 + y);
            Self::stack_item(it.b, &mut f);
            // (An item without one, like a picture, stands on its bottom edge.)
            baseline = baseline.or_else(|| Some(f.rect.y + f.baseline.unwrap_or(f.rect.h)));
            children.push(f);
        }
        frag.baseline = baseline;
    }
}

#[cfg(test)]
mod tests {
    use crate::layout::tests::boxes;

    const ITEMS: &str = "body { margin: 0; font-size: 10px; line-height: 10px } i { display: block; width: 20px; height: 10px }";

    #[test]
    fn pictures_as_high_as_their_container_make_it_as_wide_as_they_are() {
        let css = "body{margin:0;font:10px/20px a}a{display:inline-flex}.f{display:flex}svg{height:100%}.m{max-width:100%}";
        let svg = |more: &str| format!("<svg {more} viewBox='0 0 40 10'></svg>");
        let html = format!(
            "<div class=f><a id=a style='height:20px;align-items:center'>{}</a></div><div class=f style='height:20px'><a id=b>{}</a>\
             </div><div class=f style='height:30px;padding:5px'><a id=c style='display:block'>{}</a></div>\
             <a id=d style='height:10px'><span class=f><svg viewBox='0 0 40 10' id=e></svg></span></a>",
            svg("class=m"),
            svg("class=m"),
            svg(""),
        );
        let b = boxes(&html, css, 400.0);
        assert_eq!((b["a"].w, b["b"].w, b["c"].w), (80.0, 80.0, 120.0));
        assert_eq!((b["d"].w, b["e"].w, b["e"].h), (40.0, 40.0, 10.0));
    }

    #[test]
    fn a_container_of_pictures_stands_on_the_line_as_its_first_one_does() {
        let css =
            "body{margin:0;font:10px/20px a}span{display:inline-flex}a{display:flex;padding:8px}i{display:block;width:20px;height:18px}";
        // Text goes from 5 px below the top to 5 above the bottom, and 2 of that are below the line.
        let b = boxes("<div id=d>x<span id=s><a><i></i></a></span></div>", css, 200.0);
        assert_eq!((b["s"].y, b["s"].h, b["d"].h), (0.0, 34.0, 34.0));
    }

    #[test]
    fn what_scrolls_can_be_reached_also_in_reverse() {
        let at = |css: &str| {
            let html = format!("<div style='display:flex;flex-direction:column-reverse;height:15px;{css}'><i id=a></i><i id=b></i></div>");
            let b = boxes(&html, "i{flex:none;height:10px}", 200.0);
            (b["a"].y - b["b"].y, b["b"].y - 8.0)
        };
        assert_eq!(at(""), (10.0, -5.0));
        assert_eq!(at("overflow:auto"), (10.0, 0.0));
    }

    #[test]
    fn a_reversed_column_runs_from_the_bottom() {
        let b = boxes("<div style='display:flex;flex-direction:column-reverse;height:100px'><i id=a></i><i id=b></i></div>", ITEMS, 200.0);
        assert_eq!((b["a"].y, b["b"].y), (90.0, 80.0));
        let b = boxes("<div style='display:flex;flex-direction:column-reverse'><i id=a></i><i id=b></i></div>", ITEMS, 200.0);
        assert_eq!((b["a"].y, b["b"].y), (10.0, 0.0));
    }

    #[test]
    fn auto_margins_take_the_free_space_in_every_direction() {
        let css = format!("{ITEMS} #b {{ margin-top: auto }}");
        let b = boxes("<div style='display:flex;flex-direction:column;height:100px'><i id=a></i><i id=b></i></div>", &css, 200.0);
        assert_eq!((b["a"].y, b["b"].y), (0.0, 90.0));
        let b = boxes("<div style='display:flex;height:100px;align-items:center'><i id=a></i><i id=b></i></div>", &css, 200.0);
        assert_eq!((b["a"].y, b["b"].y), (45.0, 90.0), "an auto margin counts for more than align-items");
        let css = format!("{ITEMS} #b {{ margin-left: auto }}");
        let b = boxes("<div style='display:flex;flex-direction:column'><i id=a></i><i id=b></i></div>", &css, 200.0);
        assert_eq!((b["a"].x, b["b"].x), (0.0, 180.0));
    }

    #[test]
    fn what_one_item_cant_give_the_others_do() {
        // Of 100px too much, the first can give only 20: the others give the rest.
        let html = "<div style='display:flex;width:200px'><i id=a style='width:100px;min-width:80px'></i>\
                    <i id=b style='width:100px'></i><i id=c style='width:100px'></i></div>";
        let b = boxes(html, ITEMS, 400.0);
        assert_eq!((b["a"].w, b["b"].w, b["c"].w), (80.0, 60.0, 60.0));
        let html = "<div style='display:flex;width:300px'><i id=a style='width:0;flex-grow:1;max-width:50px'></i>\
                    <i id=b style='width:0;flex-grow:1'></i></div>";
        let b = boxes(html, ITEMS, 400.0);
        assert_eq!((b["a"].w, b["b"].w), (50.0, 250.0));
    }

    #[test]
    fn baselines_line_up() {
        let html =
            "<div style='display:flex;align-items:baseline'><p id=a>x</p><p id=b style='font-size:20px;line-height:20px'>x</p></div>";
        let b = boxes(html, &format!("{ITEMS} p {{ margin: 0 }}"), 200.0);
        // The letters stand 8px and 16px below the tops of their lines.
        assert_eq!((b["a"].y, b["b"].y), (8.0, 0.0));
    }

    #[test]
    fn lines_can_run_from_the_bottom_and_columns_can_wrap() {
        let html = "<div style='display:flex;flex-wrap:wrap-reverse;width:40px'><i id=a></i><i id=b></i><i id=c></i></div>";
        let b = boxes(html, ITEMS, 200.0);
        assert_eq!((b["a"].y, b["c"].y), (10.0, 0.0));
        let html = "<div style='display:flex;flex-flow:column wrap;height:20px;align-content:flex-start'><i id=a></i><i id=b></i><i id=c></i></div>";
        let b = boxes(html, ITEMS, 200.0);
        assert_eq!(((b["b"].x, b["b"].y), (b["c"].x, b["c"].y)), ((0.0, 10.0), (20.0, 0.0)));
        // Lines share the height of the container unless told otherwise.
        let html = "<div style='display:flex;flex-wrap:wrap;width:40px;height:100px'><i id=a></i><i id=b></i><i id=c></i></div>";
        assert_eq!(boxes(html, ITEMS, 200.0)["c"].y, 50.0);
    }
}
