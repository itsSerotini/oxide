//! Text in columns (CSS Multi-column Layout).
//!
//! The contents are laid out as one column that is as long as it takes. Then that is cut:
//! lines, pictures and what else can't be divided ([`Unit`]) go to the columns in turn, and
//! the boxes around them are moved with them. A box that reaches over several columns gets a
//! background and a border in each.
//!
//! What has `column-span: all` directly in the box goes across all of them, with columns of
//! their own before and after it.

use oxide_css::style::BorderStyle;

use super::{Bfc, Ctx, collapse, contained, margins};
use crate::Rect;
use crate::boxes::{BoxKind, LayoutBox};
use crate::display::{BorderPaint, Fragment, Item};

/// Columns there can be, however little room each has.
const MAX_COLUMNS: usize = 1000;

/// Something that stays in one piece: from where to where it reaches.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Unit {
    top: f32,
    bottom: f32,
}

/// A column: what of the long one goes there, and how far that moves.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Column {
    /// Where the part of the next one begins.
    end: f32,
    dx: f32,
    dy: f32,
    /// How high what is in it is.
    height: f32,
}

/// Whether what is in a box goes into columns.
pub(super) fn has_columns(b: &LayoutBox) -> bool {
    (b.style.column_count.is_some() || b.style.column_width.is_some())
        && b.node.is_some()
        && matches!(b.kind, BoxKind::Block | BoxKind::Inline(_) | BoxKind::TableCell)
}

/// How many columns there are in `w` px, how wide each is, and what is between them.
fn columns(b: &LayoutBox, w: f32) -> (usize, f32, f32) {
    let s = &*b.style;
    let gap = s.column_gap.map_or(s.font_size, |g| g.resolve(w).max(0.0));
    let most = s.column_count.map_or(usize::MAX, |n| n as usize);
    let n = match s.column_width {
        Some(least) => (((w + gap) / (least + gap).max(1.0)).floor().max(1.0) as usize).min(most),
        None => most,
    };
    let n = n.min(MAX_COLUMNS);
    (n, ((w - gap * (n - 1) as f32) / n as f32).max(0.0), gap)
}

/// Joins what overlaps, as the parts of a line do.
fn join(mut units: Vec<Unit>) -> Vec<Unit> {
    units.sort_by(|a, b| a.top.total_cmp(&b.top));
    let mut out: Vec<Unit> = Vec::with_capacity(units.len());
    for u in units {
        match out.last_mut() {
            Some(last) if u.top < last.bottom - 0.5 => last.bottom = last.bottom.max(u.bottom),
            _ => out.push(u),
        }
    }
    out
}

/// Fills columns `high` px high, one after the other: which unit each begins with.
fn fill(units: &[Unit], high: f32) -> Vec<usize> {
    let mut starts = Vec::new();
    let mut top = 0.0;
    for (i, u) in units.iter().enumerate() {
        if starts.is_empty() || u.bottom - top > high + 0.5 {
            top = if starts.is_empty() { 0.0 } else { u.top };
            starts.push(i);
        }
    }
    starts
}

/// The least height that has all units in `n` columns.
fn balance(units: &[Unit], n: usize) -> f32 {
    let total = units.last().map_or(0.0, |u| u.bottom);
    let tallest = units.iter().map(|u| u.bottom - u.top).fold(0.0, f32::max);
    let (mut low, mut high) = (tallest.max(total / n as f32), total);
    if fill(units, low).len() <= n {
        return low;
    }
    while high - low > 0.5 {
        let mid = (low + high) / 2.0;
        if fill(units, mid).len() <= n { high = mid } else { low = mid }
    }
    high
}

impl<'t> Ctx<'t, '_> {
    /// Lays out the contents of a box in columns. Returns their height.
    pub(super) fn columns(&mut self, b: &'t LayoutBox, content_w: f32, spec_h: Option<f32>, off: (f32, f32), frag: &mut Fragment) -> f32 {
        let (n, col_w, gap) = columns(b, content_w);
        if let BoxKind::Inline(items) = &b.kind {
            let mut part = Fragment::new();
            let mut bfc = Bfc::default();
            let (h, base) = self.inline(b, items, col_w, spec_h, &mut bfc, (0.0, 0.0), (0.0, 0.0), &mut part);
            part.baseline = base;
            return self.divide(b, part, h.max(bfc.bottom()), (n, col_w, gap), spec_h, off, 0.0, frag);
        }
        let mut y = 0.0;
        let mut rest = &b.children[..];
        while !rest.is_empty() {
            let spans = |c: &LayoutBox| c.style.column_span_all && !c.is_out_of_flow() && !c.is_float();
            let until = rest.iter().position(spans).unwrap_or(rest.len());
            let (group, after) = rest.split_at(until);
            if !group.is_empty() {
                let mut part = Fragment::new();
                let mut bfc = Bfc::default();
                let left = spec_h.map(|h| (h - y).max(0.0));
                let (h, _) = self.block_children(b, group, col_w, left, &mut bfc, (0.0, 0.0), (0.0, 0.0), false, false, &mut part);
                // (Only the last ones have to go into what height is left.)
                let high = left.filter(|_| after.is_empty());
                y += self.divide(b, part, h.max(bfc.bottom()), (n, col_w, gap), high, off, y, frag);
            }
            rest = after;
            // Those that go across all of them, one after the other.
            let mut pending = 0.0;
            while let Some((c, more)) = rest.split_first().filter(|(c, _)| spans(c)) {
                let mg = margins(&c.style, content_w);
                y += collapse(pending, mg.t);
                let mut f = self.block(c, content_w, spec_h, &mut Bfc::default(), (0.0, 0.0), None, false);
                let spare = (content_w - f.rect.w - mg.l - mg.r).max(0.0);
                f.rect.x = off.0 + mg.l + if mg.auto_l && mg.auto_r { spare / 2.0 } else { 0.0 };
                f.rect.y = off.1 + y;
                y += f.rect.h;
                pending = mg.b;
                if frag.baseline.is_none() {
                    frag.baseline = f.baseline.map(|bl| f.rect.y + bl);
                }
                frag.inside().children.push(f);
                rest = more;
            }
            y += pending;
        }
        y
    }

    /// Moves what is in `part`, `h` px high, into columns that begin `y` px down.
    #[allow(clippy::too_many_arguments)]
    fn divide(
        &mut self,
        b: &'t LayoutBox,
        mut part: Fragment,
        h: f32,
        (n, col_w, gap): (usize, f32, f32),
        spec_h: Option<f32>,
        off: (f32, f32),
        y: f32,
        frag: &mut Fragment,
    ) -> f32 {
        let mut units = Vec::new();
        self.units(&part, 0.0, 0, &mut units);
        let units = join(units);
        let balanced = balance(&units, n);
        let high = match spec_h {
            Some(most) if b.style.column_fill_auto => most,
            Some(most) => balanced.min(most.max(1.0)),
            None => balanced,
        };
        let starts = fill(&units, high);
        let mut cols: Vec<Column> = Vec::with_capacity(starts.len());
        for (k, &i) in starts.iter().enumerate() {
            let top = if k == 0 { 0.0 } else { units[i].top };
            let next = starts.get(k + 1).copied();
            let end = next.map_or(f32::INFINITY, |j| units[j].top);
            let bottom = next.map_or(units[units.len() - 1].bottom.max(if k == 0 { h } else { 0.0 }), |j| units[j - 1].bottom);
            cols.push(Column { end, dx: k as f32 * (col_w + gap), dy: -top, height: bottom - top });
        }
        if cols.is_empty() {
            cols.push(Column { end: f32::INFINITY, dx: 0.0, dy: 0.0, height: h });
        }
        let used = cols.iter().map(|c| c.height).fold(0.0, f32::max);
        self.rules(b, cols.len().max(1), (col_w, gap), Rect::new(off.0, off.1 + y, 0.0, spec_h.unwrap_or(used)), frag);
        let to = (off.0, off.1 + y);
        let baseline = part.baseline;
        let statics = std::mem::take(&mut part.statics);
        let inside = std::mem::take(part.inside());
        let at = |v: f32| cols.iter().find(|c| v < c.end - 0.01).unwrap_or(&cols[cols.len() - 1]);
        let out = frag.inside();
        for mut i in inside.items {
            let c = at(middle(&i));
            i.translate(to.0 + c.dx, to.1 + c.dy);
            out.items.push(i);
        }
        for mut f in inside.children {
            self.spread(&mut f, 0.0, 0, &cols);
            (f.rect.x, f.rect.y) = (f.rect.x + to.0, f.rect.y + to.1);
            out.children.push(f);
        }
        for mut s in statics {
            let c = at(s.rect.y);
            s.rect = s.rect.translate(to.0 + c.dx, to.1 + c.dy);
            frag.statics.push(s);
        }
        if frag.baseline.is_none() {
            frag.baseline = baseline.map(|bl| bl + to.1).or_else(|| frag.children().iter().find_map(|f| Some(f.rect.y + f.baseline?)));
        }
        used
    }

    /// The lines between columns.
    fn rules(&self, b: &LayoutBox, n: usize, (col_w, gap): (f32, f32), at: Rect, frag: &mut Fragment) {
        let s = &*b.style;
        if s.column_rule_width <= 0.0 || matches!(s.column_rule_style, BorderStyle::None | BorderStyle::Hidden) {
            return;
        }
        let color = s.resolve_color(s.column_rule_color);
        for k in 1..n {
            let x = at.x + k as f32 * (col_w + gap) - (gap + s.column_rule_width) / 2.0;
            let rect = Rect::new(x, at.y, s.column_rule_width, at.h);
            frag.inside().items.push(Item::Rect { rect, color, radius: Default::default() });
        }
    }

    /// Whether a fragment stays in one piece.
    fn is_whole(&self, f: &Fragment, shift: u32) -> bool {
        let Some(b) = self.by_order.get(shift.wrapping_add(f.shift).wrapping_add(f.order) as usize) else { return true };
        f.clip.is_some()
            || f.absolute
            || f.transform.is_some()
            || f.shape.is_some()
            || f.filter.is_some()
            || f.behind.is_some()
            || b.is_float()
            || b.style.break_inside_avoid
            || has_columns(b)
            || contained(b) != super::ContainerType::Normal
            || !matches!(b.kind, BoxKind::Block | BoxKind::Inline(_))
            || matches!(b.kind, BoxKind::Inline(_)) && f.children().is_empty() && f.inside.items.is_empty()
    }

    /// What stays in one piece in a fragment that begins at `y`.
    fn units(&self, f: &Fragment, y: f32, shift: u32, out: &mut Vec<Unit>) {
        for i in &f.inside.items {
            if let Some((top, bottom)) = reach(i) {
                out.push(Unit { top: y + top, bottom: y + bottom });
            }
        }
        for c in f.children() {
            let top = y + c.rect.y;
            if c.absolute {
                continue;
            }
            if self.is_whole(c, shift) || c.children().is_empty() && c.inside.items.is_empty() {
                if c.rect.h > 0.0 {
                    out.push(Unit { top, bottom: top + c.rect.h });
                }
                continue;
            }
            let before = out.len();
            self.units(c, top, shift.wrapping_add(c.shift), out);
            // Its own edges, and what room is left in it, stay with the first and the last
            // thing in it.
            let inner = &mut out[before..];
            if c.border_widths[0] + c.padding[0] > 0.0
                && let Some(first) = inner.iter_mut().min_by(|a, b| a.top.total_cmp(&b.top))
            {
                first.top = first.top.min(top);
            }
            if let Some(last) = inner.iter_mut().max_by(|a, b| a.bottom.total_cmp(&b.bottom)) {
                last.bottom = last.bottom.max(top + c.rect.h);
            }
        }
    }

    /// Moves a fragment of a box that begins at `y` in the long column to where it goes.
    /// `cols` say where from there.
    fn spread(&self, f: &mut Fragment, y: f32, shift: u32, cols: &[Column]) {
        let (top, bottom) = (y + f.rect.y, y + f.rect.bottom());
        let at = |v: f32| cols.iter().position(|c| v < c.end - 0.01).unwrap_or(cols.len() - 1);
        let first = at(top);
        let last = at((bottom - 0.02).max(top));
        let home = cols[first];
        if first == last || self.is_whole(f, shift) {
            (f.rect.x, f.rect.y) = (f.rect.x + home.dx, f.rect.y + home.dy);
            return;
        }
        // What is in it moves by itself, as seen from where the box begins now.
        let inner = shift.wrapping_add(f.shift);
        let mut statics = std::mem::take(&mut f.statics);
        for s in &mut statics {
            let c = cols[at(top + s.rect.y)];
            s.rect = s.rect.translate(c.dx - home.dx, c.dy - home.dy);
        }
        f.statics = statics;
        let decorated = f.background.is_some() || f.border.is_some() || !f.layers.is_empty() || f.shadows.is_some();
        let mut pieces = Vec::new();
        if decorated {
            let bare = Fragment { inside: Default::default(), statics: Vec::new(), baseline: None, node: None, ..f.clone() };
            for (k, c) in cols.iter().enumerate().take(last + 1).skip(first) {
                let from = if k == first { top } else { cols[k - 1].end };
                let to = if k == last { bottom } else { (c.height - c.dy).min(bottom) };
                let mut p = bare.clone();
                p.rect = Rect::new(c.dx - home.dx, from + c.dy - (top + home.dy), f.rect.w, (to - from).max(0.0));
                p.rel = (0.0, 0.0);
                (p.shift, p.order) = (0, f.order);
                (p.positioned, p.stacks, p.sticky, p.effect, p.outline) = (false, false, None, None, None);
                p.opacity = 1.0;
                (p.shape, p.filter) = (None, None);
                if let Some(BorderPaint { widths, .. }) = &mut p.border {
                    widths[0] = if k == first { widths[0] } else { 0.0 };
                    widths[2] = if k == last { widths[2] } else { 0.0 };
                }
                pieces.push(p);
            }
            (f.background, f.border, f.shadows) = (None, None, None);
            if !f.layers.is_empty() {
                f.layers.clear();
            }
        }
        let inside = f.inside();
        for i in &mut inside.items {
            let c = cols[at(top + middle(i))];
            i.translate(c.dx - home.dx, c.dy - home.dy);
        }
        for c in &mut inside.children {
            self.spread(c, top, inner, cols);
            (c.rect.x, c.rect.y) = (c.rect.x - home.dx, c.rect.y - home.dy);
        }
        inside.children.splice(0..0, pieces);
        let highest = cols[first..=last].iter().map(|c| c.height).fold(0.0, f32::max);
        let left = cols[last].dx - home.dx;
        // It reaches to the end of all of its parts.
        f.rect = Rect::new(f.rect.x + home.dx, f.rect.y + home.dy, f.rect.w + left, (highest - (top + home.dy)).max(0.0));
    }

    /// The least and the most room columns ask for, by what their contents do.
    pub(super) fn columns_intrinsic(&self, b: &LayoutBox, (min, max): (f32, f32)) -> (f32, f32) {
        let s = &*b.style;
        let between = s.column_gap.map_or(s.font_size, |g| g.px);
        let around = |w: f32| s.column_count.map_or(w, |n| w * n as f32 + between * (n - 1) as f32);

        match s.column_width {
            Some(w) => (min.min(w), around(max.min(w.max(min)))),
            None => (around(min), around(max)),
        }
    }
}

/// From where to where something painted reaches.
fn reach(i: &Item) -> Option<(f32, f32)> {
    match i {
        Item::Text { y, font, .. } => Some((*y, *y + font.line_height)),
        Item::Rect { rect, .. }
        | Item::Border { rect, .. }
        | Item::Layer { rect, .. }
        | Item::Fill { rect, .. }
        | Item::Image { rect, .. }
        | Item::Placeholder { rect } => Some((rect.y, rect.bottom())),
        Item::Field(_) => None,
    }
}

/// What says in which column it goes.
fn middle(i: &Item) -> f32 {
    reach(i).map_or(0.0, |(top, bottom)| (top + bottom) / 2.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn units_are_shared_out() {
        let lines = |n: usize| (0..n).map(|i| Unit { top: i as f32 * 10.0, bottom: i as f32 * 10.0 + 10.0 }).collect::<Vec<_>>();
        assert_eq!(fill(&lines(7), 30.0), [0, 3, 6]);
        assert!((balance(&lines(7), 3) - 30.0).abs() < 1.0);
        assert_eq!(fill(&lines(7), balance(&lines(7), 3)).len(), 3);
        assert_eq!(fill(&lines(3), balance(&lines(3), 5)).len(), 3, "no more than there is");
        // One that is higher than the others.
        let mut some = lines(4);
        some.push(Unit { top: 40.0, bottom: 100.0 });
        assert_eq!(fill(&some, balance(&some, 2)), [0, 4]);
        assert_eq!(join(vec![Unit { top: 5.0, bottom: 12.0 }, Unit { top: 0.0, bottom: 10.0 }]), [Unit { top: 0.0, bottom: 12.0 }]);
        assert!(fill(&[], 10.0).is_empty());
    }
}
