//! Box generation (CSS Display §2, CSS 2.1 §9.2).

use std::cell::{OnceCell, RefCell};
use std::collections::HashMap;
use std::sync::Arc;

use oxide_css::counters::{CounterStyles, Part};
use oxide_css::style::{BgSize, BorderStyle, BoxSizing, Display, Float, ListStylePosition, ListStyleType, Overflow, Position};
use oxide_css::values::{LengthPercentage as LP, LengthPercentageAuto as LPA, Rgba, clamp_length};
use oxide_css::{ComputedStyle, Styles};
use oxide_html::checked::flag;
use oxide_html::{Document, FormState, NodeData, NodeId, form};

use crate::counters::{self, Counted};
use crate::display::Hit;

/// A text field being edited: the caret and the selection (in chars), and the text being
/// composed with an input method.
#[derive(Debug, PartialEq)]
pub struct Editing {
    pub caret: usize,
    pub selection: Option<(usize, usize)>,
    pub preedit: String,
}

/// A control the user can type in.
#[derive(Debug, PartialEq)]
pub struct Field {
    /// It has the focus.
    pub editing: Option<Editing>,
}

#[derive(Debug, PartialEq)]
pub enum Replaced {
    /// `<img>`, `<video>`, `<canvas>`, `<iframe>`…. With `by_node`, the browser paints the
    /// element's content (an image, a frame); the others are placeholders.
    /// `fills`: it has a shape but no size, so it is as wide as there is room.
    Image { width: f32, height: f32, intrinsic: Option<(f32, f32)>, node: NodeId, by_node: bool, ratio: Option<f32>, fills: bool },
    /// Form controls showing text: buttons, selects and text fields. `rows` is a
    /// `<textarea>`'s visible line count (0 for single-line controls).
    Control { text: String, placeholder: bool, width: f32, rows: u32, field: Option<Field>, picker: Option<Picker> },
    /// A checkbox or radio button (13×13), drawn natively. `mixed`: `:indeterminate`.
    Check { checked: bool, radio: bool, mixed: bool },
    /// `<input type=range>`: how far along its value is, from 0 to 1.
    Slider { place: f32 },
    /// `<progress>` and `<meter>`.
    Gauge(form::Gauge),
    /// `<input type=color>`.
    Swatch { color: Rgba },
    /// `<input type=file>`: what is chosen, and whether that can be several.
    Files { name: String, many: bool },
}

/// What the sign at the end of a field opens.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Picker {
    Date,
    Time,
    /// The options of a menu.
    Menu,
}

#[derive(Debug)]
pub enum InlineItem {
    Text {
        text: String,
        style: Arc<ComputedStyle>,
        link: Hit,
        /// The text node it is the text of (`None`: generated).
        node: Option<NodeId>,
    },
    /// Start of an inline element (its left padding/border/margin, background span).
    Start {
        style: Arc<ComputedStyle>,
        node: NodeId,
    },
    End {
        style: Arc<ComputedStyle>,
        node: NodeId,
    },
    /// An atomic inline: inline-block, inline-flex, inline-table or a replaced element. Or a
    /// box out of flow, that only marks where it would be.
    Atomic {
        lbox: Box<LayoutBox>,
        link: Option<NodeId>,
    },
    Break {
        style: Arc<ComputedStyle>,
    },
}

impl InlineItem {
    /// Whether `o` is the same item, apart from the boxes inside.
    fn is_like(&self, o: &InlineItem) -> bool {
        use InlineItem::*;
        match (self, o) {
            (Text { text: a, style: sa, link: la, node: na }, Text { text: b, style: sb, link: lb, node: nb }) => {
                a == b && la == lb && na == nb && same_style(sa, sb)
            }
            (Start { style: a, node: na }, Start { style: b, node: nb }) | (End { style: a, node: na }, End { style: b, node: nb }) => {
                na == nb && same_style(a, b)
            }
            (Atomic { link: a, .. }, Atomic { link: b, .. }) => a == b,
            (Break { style: a }, Break { style: b }) => same_style(a, b),
            _ => false,
        }
    }
}

/// The picker of an `<input>` of this type, if it has a field too.
fn picker(ty: &str) -> Option<Picker> {
    match ty {
        "date" | "month" | "week" | "datetime-local" => Some(Picker::Date),
        "time" => Some(Picker::Time),
        _ => None,
    }
}

/// Whether two styles are the same to layout, which doesn't use custom properties (there
/// can be thousands).
fn same_style(a: &Arc<ComputedStyle>, b: &Arc<ComputedStyle>) -> bool {
    // (A style is long, and most are the very same.)
    if Arc::ptr_eq(a, b) {
        return true;
    }
    if Arc::ptr_eq(&a.custom, &b.custom) {
        return a == b;
    }
    let mut a = (**a).clone();
    a.custom = b.custom.clone();
    a == **b
}

#[derive(Debug)]
pub enum BoxKind {
    /// A block container whose children are all block-level boxes.
    Block,
    /// A block container establishing an inline formatting context.
    Inline(Vec<InlineItem>),
    Flex,
    Table,
    TableRow,
    TableCell,
    Replaced(Replaced),
}

/// What layout needs to know about a box's element besides its style.
#[derive(Debug, Clone, PartialEq)]
pub struct Attrs {
    pub button: bool,
    /// A control that can't be used.
    pub disabled: bool,
    pub colspan: usize,
    /// 0 means "to the end of the table".
    pub rowspan: usize,
    /// How many columns a `<col>` stands for.
    pub span: usize,
    /// What stands before a list item that has a number.
    pub marker: Option<Arc<str>>,
    /// An item of a flex container or grid: it keeps its floats and margins to itself.
    pub item: bool,
    /// Of a fixed box: the element around it whose `clip-path` cuts it off as well.
    pub cut_by: Option<NodeId>,
    /// Of a fixed box: the element around it that stacks what is in it.
    pub stacked_in: Option<NodeId>,
}

impl Attrs {
    /// Those of a box without an element.
    const NONE: Self =
        Self { button: false, disabled: false, colspan: 1, rowspan: 1, span: 1, marker: None, item: false, cut_by: None, stacked_in: None };
}

/// The style of what `n` is laid out in.
fn style_of_container<'b>(b: &'b Builder<'_>, n: NodeId) -> Option<&'b ComputedStyle> {
    let around = std::iter::successors(b.doc.flat_parent(n), |&p| b.doc.flat_parent(p));
    around.filter_map(|p| b.styles.get(p)).find(|s| s.display != Display::Contents)
}

impl Builder<'_> {
    fn attrs(&self, n: NodeId, style: &ComputedStyle) -> Attrs {
        let doc = self.doc;
        let Some(e) = doc.element(n) else { return Attrs::NONE };
        let number = |a: &str| e.attr(a).and_then(|v| v.trim().parse::<usize>().ok()).unwrap_or(1);
        let numbered = style.display == Display::ListItem && style.list_style_type.counts();
        let holders = || {
            use oxide_css::style::Position;
            // (Up to its containing block, which holds it like any other box.)
            let around = std::iter::successors(doc.flat_parent(n), |&p| doc.flat_parent(p));
            let styled = around.filter_map(|p| Some((p, self.styles.get(p)?)));
            let free: Vec<_> = styled.take_while(|(_, s)| !s.is_transformed() && !s.holds_by_filter()).collect();
            let item = |p: NodeId| {
                style_of_container(self, p)
                    .is_some_and(|s| matches!(s.display, Display::Flex | Display::InlineFlex | Display::Grid | Display::InlineGrid))
            };
            let stacks = |(p, s): &&(NodeId, &ComputedStyle)| {
                matches!(s.position, Position::Fixed | Position::Sticky)
                    || s.opacity < 1.0
                    || s.look.clip_path.is_some()
                    || s.composited.is_some()
                    || s.z_index.is_some() && (s.position != Position::Static || item(*p))
            };
            let cut_by = free.iter().find(|(_, s)| s.look.clip_path.is_some()).map(|f| f.0);
            (cut_by, free.iter().find(stacks).map(|f| f.0))
        };
        let fixed = style.position == oxide_css::style::Position::Fixed && style.top_layer == 0;
        let (cut_by, stacked_in) = if fixed { holders() } else { (None, None) };
        Attrs {
            cut_by,
            stacked_in,
            button: &*e.name == "button",
            disabled: e.attr("disabled").is_some(),
            colspan: number("colspan").clamp(1, 1000),
            rowspan: number("rowspan").min(65534),
            span: number("span").clamp(1, 1000),
            marker: numbered.then(|| self.marker(n, style)),
            item: false,
        }
    }

    /// What is before a list item that is numbered.
    fn marker(&self, n: NodeId, style: &ComputedStyle) -> Arc<str> {
        let own = *self.own_numbers.get_or_init(|| self.styles.all().any(counters::changes_items));
        let place = own.then(|| self.counted().item(n)).flatten().unwrap_or_else(|| ordinal(self.doc, n));
        Arc::from(self.written().marker(place, &style.list_style_type))
    }

    /// The page's `@counter-style`s.
    fn written(&self) -> &CounterStyles {
        self.written.get_or_init(|| self.styles.counter_styles())
    }

    fn counted(&self) -> &Counted {
        self.counted.get_or_init(|| counters::count(self.doc, self.styles, self.written(), ordinal))
    }
}

/// The number of list item `n`: its `value`, or else its place in the list.
fn ordinal(doc: &Document, n: NodeId) -> i64 {
    let number = |e: NodeId, a: &str| doc.element(e).and_then(|e| e.attr(a)).and_then(|v| v.trim().parse::<i64>().ok());
    if let Some(v) = number(n, "value") {
        return v;
    }
    let list = doc.parent_element(n);
    let item = |c: &NodeId| doc.element(*c).is_some_and(|e| &*e.name == "li");
    let back = list.and_then(|l| doc.element(l)).is_some_and(|e| &*e.name == "ol" && e.attr("reversed").is_some());
    let step = if back { -1 } else { 1 };
    let mut after = 0i64;
    for c in std::iter::successors(doc.prev_element_sibling(n), |c| doc.prev_element_sibling(*c)).filter(item) {
        after += step;
        if let Some(v) = number(c, "value") {
            return v.saturating_add(after);
        }
    }
    let start = list.and_then(|l| number(l, "start"));
    let first = start.unwrap_or_else(|| if back { doc.children(list.unwrap_or(n)).filter(item).count() as i64 } else { 1 });
    first.saturating_add(after)
}

#[derive(Debug)]
pub struct LayoutBox {
    pub node: Option<NodeId>,
    pub style: Arc<ComputedStyle>,
    pub kind: BoxKind,
    pub children: Vec<LayoutBox>,
    /// The nearest `a[href]` ancestor, for hit-testing.
    pub link: Option<NodeId>,
    /// Its place in tree order, for painting ([`LayoutBox::number`]).
    pub order: u32,
    pub attrs: Attrs,
}

impl LayoutBox {
    /// This subtree's boxes in the order [`number`](Self::number) counts them.
    pub fn in_order<'t>(&'t self, out: &mut Vec<&'t LayoutBox>) {
        out.push(self);
        if let BoxKind::Inline(items) = &self.kind {
            for i in items {
                if let InlineItem::Atomic { lbox, .. } = i {
                    lbox.in_order(out);
                }
            }
        }
        for c in &self.children {
            c.in_order(out);
        }
    }

    /// Whether `o` is the same box, apart from the boxes inside.
    pub(crate) fn is_like(&self, o: &LayoutBox) -> bool {
        let kind = match (&self.kind, &o.kind) {
            (BoxKind::Inline(a), BoxKind::Inline(b)) => a.len() == b.len() && a.iter().zip(b).all(|(a, b)| a.is_like(b)),
            (BoxKind::Replaced(a), BoxKind::Replaced(b)) => a == b,
            (a, b) => std::mem::discriminant(a) == std::mem::discriminant(b),
        };
        kind && self.node == o.node && self.link == o.link && self.attrs == o.attrs && same_style(&self.style, &o.style)
    }

    /// Gives those with widths in `ch` the ones their fonts say.
    pub fn fit_letters(&mut self, m: &mut dyn crate::text::TextMeasurer) {
        if self.style.goes_by_letters() {
            let mut font = crate::text::FontSpec::from_style(&self.style);
            font.letter_spacing = 0.0;
            let zero = m.width("0", &font);
            Arc::make_mut(&mut self.style).with_zero(zero);
        }
        if let BoxKind::Inline(items) = &mut self.kind {
            for i in items {
                if let InlineItem::Atomic { lbox, .. } = i {
                    lbox.fit_letters(m);
                }
            }
        }
        for c in &mut self.children {
            c.fit_letters(m);
        }
    }

    /// Numbers this subtree's boxes in tree order, from `next`.
    pub fn number(&mut self, next: &mut u32) {
        self.order = *next;
        *next += 1;
        if let BoxKind::Inline(items) = &mut self.kind {
            for i in items {
                if let InlineItem::Atomic { lbox, .. } = i {
                    lbox.number(next);
                }
            }
        }
        for c in &mut self.children {
            c.number(next);
        }
    }

    pub fn is_out_of_flow(&self) -> bool {
        matches!(self.style.position, Position::Absolute | Position::Fixed)
    }

    pub fn is_float(&self) -> bool {
        self.style.float != Float::None && !self.is_out_of_flow()
    }

    /// Number of boxes in this subtree (for stats).
    pub fn count(&self) -> usize {
        let inline_atomics: usize = match &self.kind {
            BoxKind::Inline(items) => items
                .iter()
                .map(|i| match i {
                    InlineItem::Atomic { lbox, .. } => lbox.count(),
                    _ => 0,
                })
                .sum(),
            _ => 0,
        };
        1 + inline_atomics + self.children.iter().map(LayoutBox::count).sum::<usize>()
    }
}

/// Whose image it is.
#[derive(Debug, Clone, Copy)]
pub enum Pictured<'a> {
    Node(NodeId),
    /// The address of one in generated content.
    Url(&'a str),
}

/// Intrinsic sizes of loaded images.
pub type ImageSizes<'a> = &'a dyn Fn(Pictured<'_>) -> Option<(f32, f32)>;

struct Builder<'a> {
    doc: &'a Document,
    styles: &'a Styles,
    sizes: ImageSizes<'a>,
    form: &'a FormState,
    /// Found out when something asks.
    written: OnceCell<CounterStyles>,
    counted: OnceCell<Counted>,
    /// Whether the page numbers list items in its own way.
    own_numbers: OnceCell<bool>,
    anonymous: RefCell<&'a mut Anonymous>,
}

/// The styles of boxes without an element, by those of the boxes they are in: the same from one
/// layout to the next, so that nothing has to compare them.
#[derive(Default)]
pub struct Anonymous {
    /// By where the outer style is, which is held: nothing else gets there.
    of: HashMap<usize, (Arc<ComputedStyle>, Arc<ComputedStyle>)>,
    before: HashMap<usize, (Arc<ComputedStyle>, Arc<ComputedStyle>)>,
}

impl Anonymous {
    fn get(&mut self, parent: &Arc<ComputedStyle>) -> Arc<ComputedStyle> {
        let key = Arc::as_ptr(parent) as usize;
        let before = &mut self.before;
        let new = || before.remove(&key).unwrap_or_else(|| (parent.clone(), anonymous_style(parent)));
        self.of.entry(key).or_insert_with(new).1.clone()
    }
}

/// Builds the box tree for the document element. `None` if it renders nothing.
pub fn build(doc: &Document, styles: &Styles, form: &FormState, sizes: ImageSizes<'_>, anonymous: &mut Anonymous) -> Option<LayoutBox> {
    let root = doc.document_element()?;
    anonymous.before = std::mem::take(&mut anonymous.of);
    let b = Builder {
        doc,
        styles,
        sizes,
        form,
        written: OnceCell::new(),
        counted: OnceCell::new(),
        own_numbers: OnceCell::new(),
        anonymous: RefCell::new(anonymous),
    };
    let root = b.element(root, None);
    b.anonymous.into_inner().before = HashMap::new();
    root
}

enum Child {
    Block(LayoutBox),
    Inline(InlineItem),
}

impl Child {
    /// A box that ends the line it is in, or if it is out of flow, only has its place there.
    fn of(b: LayoutBox) -> Self {
        match b.is_out_of_flow() {
            true => Self::Inline(InlineItem::Atomic { link: None, lbox: Box::new(b) }),
            false => Self::Block(b),
        }
    }
}

fn is_link(doc: &Document, n: NodeId) -> bool {
    doc.element(n).is_some_and(|e| matches!(&*e.name, "a" | "area") && e.attr("href").is_some())
}

fn anonymous_style(parent: &ComputedStyle) -> Arc<ComputedStyle> {
    let mut s = ComputedStyle::inherit(parent);
    s.display = Display::Block;
    // Its lines are the parent's.
    s.text_ellipsis = parent.text_ellipsis && parent.overflow_x != Overflow::Visible;
    s.border_width = oxide_css::style::Sides::all(0.0);
    Arc::new(s)
}

impl<'a> Builder<'a> {
    fn style(&self, n: NodeId) -> Option<Arc<ComputedStyle>> {
        self.styles.get_arc(n).cloned()
    }

    /// A box for an element, or `None` for `display: none`.
    fn element(&self, n: NodeId, link: Option<NodeId>) -> Option<LayoutBox> {
        let style = self.style(n)?;
        if style.display == Display::None {
            return None;
        }
        let link = if is_link(self.doc, n) { Some(n) } else { link };
        if let Some(r) = self.replaced(n, &style) {
            return Some(LayoutBox {
                node: Some(n),
                attrs: self.attrs(n, &style),
                style,
                kind: BoxKind::Replaced(r),
                children: Vec::new(),
                link,
                order: 0,
            });
        }
        let kind_hint = match style.display {
            Display::Flex | Display::InlineFlex | Display::Grid | Display::InlineGrid => Some(BoxKind::Flex),
            Display::Table | Display::InlineTable => Some(BoxKind::Table),
            Display::TableRow => Some(BoxKind::TableRow),
            Display::TableCell => Some(BoxKind::TableCell),
            _ => None,
        };
        let children = self.children(n, &style, link);
        Some(match kind_hint {
            Some(BoxKind::Flex) => {
                // Every in-flow child of a flex container is a flex item (anonymous for text).
                let mut kids = self.block_level_children(children, &style, true);
                kids.iter_mut().for_each(|k| k.attrs.item = true);
                LayoutBox { node: Some(n), attrs: self.attrs(n, &style), style, kind: BoxKind::Flex, children: kids, link, order: 0 }
            }
            Some(kind @ (BoxKind::Table | BoxKind::TableRow)) => {
                let kids = in_cells(self.block_level_children(children, &style, false), &style);
                let mut b = LayoutBox { node: Some(n), attrs: self.attrs(n, &style), style, kind, children: kids, link, order: 0 };
                if b.style.border_collapse && matches!(b.kind, BoxKind::Table) {
                    crate::collapse::collapse(&mut b);
                }
                b
            }
            None if is_row_group(style.display) => {
                let kids = in_cells(self.block_level_children(children, &style, false), &style);
                LayoutBox { node: Some(n), attrs: self.attrs(n, &style), style, kind: BoxKind::Block, children: kids, link, order: 0 }
            }
            Some(BoxKind::TableCell) | None => {
                let mut b = self.container(n, style, children, link);
                if matches!(b.style.display, Display::TableCell) {
                    b.kind = match b.kind {
                        BoxKind::Inline(items) => {
                            // Cells keep their inline content in an anonymous child.
                            let anon = LayoutBox {
                                node: None,
                                attrs: Attrs::NONE,
                                style: self.anonymous.borrow_mut().get(&b.style),
                                kind: BoxKind::Inline(items),
                                children: Vec::new(),
                                link,
                                order: 0,
                            };
                            b.children.insert(0, anon);
                            BoxKind::TableCell
                        }
                        _ => BoxKind::TableCell,
                    };
                }
                b
            }
            Some(_) => unreachable!(),
        })
    }

    fn replaced(&self, n: NodeId, style: &ComputedStyle) -> Option<Replaced> {
        let e = self.doc.element(n).filter(|e| &*e.name != "object" || !self.is_fallback(n))?;
        let px = |l: oxide_css::values::LengthPercentageAuto| l.lp().filter(|l| l.percent == 0.0).map(|l| l.px);
        let sane = |v: &f32| v.is_finite();
        let attr_px = |a: &str| e.attr(a).and_then(|v| v.trim().trim_end_matches("px").parse::<f32>().ok()).filter(sane);
        let limits = |w: f32, h: f32| within(style, w, h);
        // `own`: the size it has by itself, if that has a shape to keep.
        let size = |own: Option<(f32, f32)>, (dw, dh): (f32, f32)| {
            let shape = own.map(|(w, h)| w / h).filter(|r| r.is_finite() && *r > 0.0);
            let said = style.aspect_ratio.value();
            let ratio =
                if style.aspect_ratio.auto { shape.or(said) } else { said.or(shape.filter(|_| style.aspect_ratio.ratio.is_some())) };
            let (dw, dh) = match ratio {
                Some(r) if Some(r) != shape && dw > 0.0 => (dw, dw / r),
                _ => (dw, dh),
            };
            let (w, h) = match (px(style.width), px(style.height), ratio) {
                (Some(w), Some(h), _) => (w, h),
                (Some(w), None, Some(r)) => (w, w / r),
                (None, Some(h), Some(r)) => (h * r, h),
                // Limits in px keep its shape too (CSS 2.2 §10.4).
                (None, None, Some(_)) if dw > 0.0 && dh > 0.0 => limits(dw, dh),
                (w, h, _) => (w.unwrap_or(dw), h.unwrap_or(dh)),
            };
            (clamp_length(w), clamp_length(h), ratio)
        };
        let natural = |n| (self.sizes)(Pictured::Node(n)).map(|(w, h)| (w * style.zoom, h * style.zoom));
        Some(match &*e.name {
            "img" => {
                let intrinsic = natural(n);
                let (width, height, ratio) = size(intrinsic, intrinsic.unwrap_or((0.0, 0.0)));
                Replaced::Image { width, height, intrinsic, node: n, by_node: true, ratio, fills: false }
            }
            "svg" => {
                // Painted by node (the browser rasterises it). Its attributes say its own size
                // whatever styles say, and its viewBox the shape where they don't; without
                // either it is 300×150 as other replaced elements.
                let vb = e.attr("viewbox").and_then(|v| {
                    let n: Vec<f32> =
                        v.split(|c: char| c == ',' || c.is_whitespace()).filter_map(|s| s.parse().ok()).filter(sane).collect();
                    (n.len() == 4 && n[2] > 0.0 && n[3] > 0.0).then(|| (n[2], n[3]))
                });
                let said = |a: &str| {
                    let v = e.attr(a)?.trim();
                    let end = v.find(|c: char| c.is_ascii_alphabetic() || c == '%').unwrap_or(v.len());
                    let unit = match &*v[end..].to_ascii_lowercase() {
                        "" | "px" => style.zoom,
                        "em" => style.font_size,
                        "ex" => style.font_size / 2.0,
                        "pt" => 4.0 / 3.0 * style.zoom,
                        _ => return None,
                    };
                    v[..end].trim().parse::<f32>().ok().map(|n| n * unit).filter(|n| n.is_finite() && *n >= 0.0)
                };
                let own = match (said("width"), said("height"), vb.map(|(w, h)| w / h)) {
                    (Some(w), None, Some(r)) => (w, w / r),
                    (None, Some(h), Some(r)) => (h * r, h),
                    (None, None, Some(_)) => vb.unwrap_or_default(),
                    (w, h, _) => (w.unwrap_or(300.0), h.unwrap_or(150.0)),
                };
                let sized = said("width").or(said("height")).is_some();
                let (width, height, ratio) = size(Some(own), own);
                let fills = vb.is_some() && !sized && style.width.is_auto() && px(style.height).is_none() && ratio.is_some();
                Replaced::Image { width, height, intrinsic: None, node: n, by_node: true, ratio, fills }
            }
            "video" => {
                // Painted by node (the browser shows the current picture); sized by its
                // pictures once known, else the 300×150 default.
                let intrinsic = natural(n);
                let (width, height, ratio) = size(intrinsic, intrinsic.unwrap_or((300.0, 150.0)));
                Replaced::Image { width, height, intrinsic, node: n, by_node: true, ratio, fills: false }
            }
            "canvas" => {
                // Its attributes are the size of its bitmap.
                let own = (attr_px("width").unwrap_or(300.0).max(0.0), attr_px("height").unwrap_or(150.0).max(0.0));
                let (width, height, ratio) = size(Some(own), own);
                Replaced::Image { width, height, intrinsic: None, node: n, by_node: true, ratio, fills: false }
            }
            "iframe" | "embed" | "object" => {
                let (width, height, ratio) = size(None, (300.0, 150.0));
                Replaced::Image { width, height, intrinsic: None, node: n, by_node: &*e.name == "iframe", ratio, fills: false }
            }
            "input" => {
                let ty = e.attr("type").unwrap_or("text").to_ascii_lowercase();
                match ty.as_str() {
                    "checkbox" | "radio" => Replaced::Check {
                        checked: self.doc.is_checked(n),
                        radio: ty == "radio",
                        mixed: self.doc.has_flag(n, flag::INDETERMINATE),
                    },
                    "range" => {
                        let slider = form::slider(self.doc, n)?;
                        let value = form::number(&self.form.value(self.doc, n)).unwrap_or(slider.min);
                        Replaced::Slider { place: slider.place(value) as f32 }
                    }
                    "color" => {
                        let value = self.form.value(self.doc, n);
                        Replaced::Swatch {
                            color: Rgba::rgb(u32::from_str_radix(value.trim_start_matches('#'), 16).unwrap_or(0) & 0xffffff),
                        }
                    }
                    "file" => Replaced::Files { name: self.form.value(self.doc, n), many: e.attr("multiple").is_some() },
                    "submit" | "button" | "reset" => Replaced::Control {
                        text: e
                            .attr("value")
                            .unwrap_or(match &*ty {
                                "reset" => "Reset",
                                "submit" => "Submit",
                                _ => "",
                            })
                            .to_string(),
                        placeholder: false,
                        width: 0.0,
                        rows: 0,
                        field: None,
                        picker: None,
                    },
                    _ => {
                        let (text, placeholder) = self.field_text(n);
                        let cols = e.attr("size").and_then(|s| s.parse::<f32>().ok()).filter(sane).unwrap_or(20.0).min(10_000.0);
                        Replaced::Control {
                            text,
                            placeholder,
                            // (As wide as in other browsers: more than so many of its letters.)
                            width: cols * style.font_size * 0.6413,
                            rows: 0,
                            field: self.field(n),
                            picker: picker(&ty),
                        }
                    }
                }
            }
            "textarea" => {
                let cols = e.attr("cols").and_then(|s| s.parse::<f32>().ok()).filter(sane).unwrap_or(20.0).min(10_000.0);
                let (text, placeholder) = self.field_text(n);
                let rows = e.attr("rows").and_then(|s| s.trim().parse::<u32>().ok()).filter(|r| *r > 0).unwrap_or(2);
                Replaced::Control {
                    text,
                    placeholder,
                    // With room for a scrollbar.
                    width: cols * style.font_size * 0.55 + 15.0,
                    rows: rows.min(1000),
                    field: self.field(n),
                    picker: None,
                }
            }
            "progress" | "meter" => Replaced::Gauge(form::gauge(self.doc, n)?),
            // A list box is a box like others.
            "select" if form::list_rows(self.doc, n).is_some() => return None,
            "select" => {
                // The selected option (or the first), with a sign that it opens.
                let label = self
                    .doc
                    .shown_option(n)
                    .map(|o| self.doc.text_content(o).split_whitespace().collect::<Vec<_>>().join(" "))
                    .unwrap_or_default();
                Replaced::Control {
                    text: label,
                    placeholder: false,
                    width: 0.0,
                    rows: 0,
                    field: None,
                    picker: style.appearance.then_some(Picker::Menu),
                }
            }
            _ => return None,
        })
    }

    /// The state of control `n`, if the user can type in it.
    fn field(&self, n: NodeId) -> Option<Field> {
        let editing = self.form.caret_in(n).map(|caret| Editing {
            caret,
            selection: self.form.selection_in(n),
            preedit: self.form.preedit.clone().unwrap_or_default(),
        });
        form::is_text_field(self.doc, n).then_some(Field { editing })
    }

    /// What a text field shows: its value (masked for passwords), else its placeholder.
    fn field_text(&self, n: NodeId) -> (String, bool) {
        let value = self.form.value(self.doc, n);
        if value.is_empty() {
            let own = || self.doc.element(n).and_then(|e| e.attr("placeholder"));
            let ph = form::date_format(self.doc, n).or_else(own).unwrap_or("");
            return (ph.to_string(), true);
        }
        if form::is_password(self.doc, n) {
            return (form::mask(&value), false);
        }
        // Textareas keep their line breaks; single-line fields can't contain any.
        (value.replace('\r', ""), false)
    }

    fn children(&self, n: NodeId, style: &Arc<ComputedStyle>, link: Option<NodeId>) -> Vec<Child> {
        let mut out = Vec::new();
        // (Markers outside are drawn beside the box.)
        let marked = style.display == Display::ListItem && style.list_style_type != ListStyleType::None && !style.look.no_marker;
        if marked && style.list_style_position == ListStylePosition::Inside {
            let kind = &style.list_style_type;
            let sign = if kind.counts() { self.marker(n, style) } else { Arc::from(CounterStyles::default().marker(1, kind)) };
            let mut own = style.clone();
            if let Some(c) = style.look.marker {
                Arc::make_mut(&mut own).color = style.resolve_color(c);
            }
            out.push(Child::Inline(InlineItem::Text { text: format!("{sign} "), link: hit_of(&own, link, n), style: own, node: None }));
        }
        if let Some(ps) = self.styles.before(n) {
            self.pseudo(n, ps, false, link, &mut out);
        }
        // The flat tree: hosts show their shadow tree, slots their assigned nodes.
        for c in self.shown(n) {
            self.child(n, c, style, link, &mut out);
        }
        if let Some(ps) = self.styles.after(n) {
            self.pseudo(n, ps, true, link, &mut out);
        }
        out
    }

    /// The children of `n` in the flat tree that have boxes: of a `<details>`, its summary
    /// comes first, and the rest only while it is open, whatever styles say.
    fn shown(&self, n: NodeId) -> Vec<NodeId> {
        let mut kids = self.doc.flat_children(n);
        if let Some(e) = self.doc.element(n).filter(|e| &*e.name == "details") {
            let of = |k: &NodeId| self.doc.element(*k).is_some_and(|e| &*e.name == "summary");
            let summary = kids.iter().position(of).map(|i| kids.remove(i));
            if e.attr("open").is_none() {
                kids.clear();
            }
            kids.splice(0..0, summary);
        }
        kids
    }

    /// A `::before`/`::after` box with its generated text.
    fn pseudo(&self, n: NodeId, ps: &Arc<ComputedStyle>, after: bool, link: Option<NodeId>, out: &mut Vec<Child>) {
        let text = if counters::writes(ps) { self.counted().text(n, after, ps) } else { Counted::default().text(n, after, ps) };
        let text_item = |text: String| InlineItem::Text { text, style: ps.clone(), link: hit_of(ps, link, n), node: None };
        // (Text beside an image isn't counted in.)
        let pictures = ps.content.iter().flat_map(|c| c.iter()).any(|p| matches!(p, Part::Image(_)));
        let items = || -> Vec<InlineItem> {
            let parts = ps.content.iter().flat_map(|c| c.iter());
            let item = |p: &Part| match p {
                Part::Text(t) => Some(text_item(t.to_string())),
                Part::Image(u) => self.picture(u, ps, link),
                Part::Counter { .. } => None,
            };
            if pictures {
                parts.filter_map(item).collect()
            } else {
                Some(text.clone()).filter(|t| !t.is_empty()).map(text_item).into_iter().collect()
            }
        };
        match ps.display {
            Display::Inline => {
                out.push(Child::Inline(InlineItem::Start { style: ps.clone(), node: n }));
                out.extend(items().into_iter().map(Child::Inline));
                out.push(Child::Inline(InlineItem::End { style: ps.clone(), node: n }));
            }
            d => {
                let items = items();
                let kind = if items.is_empty() { BoxKind::Block } else { BoxKind::Inline(items) };
                let b = LayoutBox { node: None, attrs: Attrs::NONE, style: ps.clone(), kind, children: Vec::new(), link, order: 0 };
                if d.is_inline_level() && ps.float == Float::None {
                    out.push(Child::Inline(InlineItem::Atomic { lbox: Box::new(b), link }));
                } else {
                    out.push(Child::of(b));
                }
            }
        }
    }

    /// An image in generated content: a box of its size with it as the background.
    fn picture(&self, url: &Arc<str>, ps: &ComputedStyle, link: Option<NodeId>) -> Option<InlineItem> {
        use oxide_css::paint::{ImageSource, Layers};
        use oxide_css::values::LengthPercentageAuto as LPA;
        let (w, h) = (self.sizes)(Pictured::Url(url))?;
        let mut s = ComputedStyle::inherit(ps);
        s.display = Display::InlineBlock;
        (s.width, s.height) = (LPA::Lp(LP::px(w)), LPA::Lp(LP::px(h)));
        s.background_image = Layers::one(Some(ImageSource::Url(url.clone())));
        s.background_size = Layers::one(BgSize::Explicit(LPA::Lp(LP::px(w)), LPA::Lp(LP::px(h))));
        let lbox =
            LayoutBox { node: None, attrs: Attrs::NONE, style: Arc::new(s), kind: BoxKind::Block, children: Vec::new(), link, order: 0 };
        Some(InlineItem::Atomic { lbox: Box::new(lbox), link })
    }

    fn child(&self, parent: NodeId, c: NodeId, parent_style: &Arc<ComputedStyle>, link: Option<NodeId>, out: &mut Vec<Child>) {
        match &self.doc.node(c).data {
            NodeData::Text(t) => {
                out.push(Child::Inline(InlineItem::Text {
                    text: t.clone(),
                    style: parent_style.clone(),
                    link: hit_of(parent_style, link, parent),
                    node: Some(c),
                }));
            }
            NodeData::Element(e) => {
                let Some(style) = self.style(c) else { return };
                let elink = if is_link(self.doc, c) { Some(c) } else { link };
                if style.display != Display::None
                    && let Some(b) = self.styles.backdrop(c)
                {
                    let style = b.clone();
                    out.push(Child::of(LayoutBox {
                        node: None,
                        attrs: Attrs::NONE,
                        style,
                        kind: BoxKind::Block,
                        children: Vec::new(),
                        link: None,
                        order: 0,
                    }));
                }
                match style.display {
                    Display::None => {}
                    Display::Contents => {
                        for gc in self.shown(c) {
                            self.child(c, gc, &style, elink, out);
                        }
                    }
                    _ if &*e.name == "br" => out.push(Child::Inline(InlineItem::Break { style })),
                    Display::Inline
                        if !self.is_replaced(c)
                            && style.float == Float::None
                            && !matches!(style.position, Position::Absolute | Position::Fixed) =>
                    {
                        let kids = self.children(c, &style, elink);
                        if kids.iter().all(|k| matches!(k, Child::Inline(_))) {
                            out.push(Child::Inline(InlineItem::Start { style: style.clone(), node: c }));
                            out.extend(kids);
                            out.push(Child::Inline(InlineItem::End { style, node: c }));
                        } else {
                            // Block-in-inline: treat the inline as a block (simplified split).
                            out.push(Child::Block(self.container(c, style, kids, elink)));
                        }
                    }
                    d if d.is_inline_level()
                        && style.float == Float::None
                        && !matches!(style.position, Position::Absolute | Position::Fixed) =>
                    {
                        if let Some(b) = self.element(c, link) {
                            out.push(Child::Inline(InlineItem::Atomic { lbox: Box::new(b), link: elink }));
                        }
                    }
                    _ => {
                        if let Some(b) = self.element(c, link) {
                            out.push(Child::of(b));
                        }
                    }
                }
            }
            _ => {}
        }
    }

    /// Whether an `<object>` shows what is in it: it has nothing to show itself, or there is
    /// something for browsers that can't.
    fn is_fallback(&self, n: NodeId) -> bool {
        let shows = |c: NodeId| match &self.doc.node(c).data {
            NodeData::Text(t) => !t.trim().is_empty(),
            NodeData::Element(e) => &*e.name != "param",
            _ => false,
        };
        self.doc.element(n).is_some_and(|e| e.attr("data").is_none()) || self.doc.children(n).any(shows)
    }

    fn is_replaced(&self, n: NodeId) -> bool {
        self.doc.element(n).is_some_and(|e| {
            matches!(
                &*e.name,
                "img" | "svg" | "video" | "canvas" | "iframe" | "embed" | "object" | "input" | "textarea" | "select" | "progress" | "meter"
            ) && form::list_rows(self.doc, n).is_none()
                && !(&*e.name == "object" && self.is_fallback(n))
        })
    }

    /// A block container: an IFC if all children are inline, else block children with
    /// inline runs wrapped in anonymous blocks.
    fn container(&self, n: NodeId, style: Arc<ComputedStyle>, children: Vec<Child>, link: Option<NodeId>) -> LayoutBox {
        if children.iter().all(|c| matches!(c, Child::Inline(_))) {
            let items: Vec<InlineItem> = children
                .into_iter()
                .map(|c| match c {
                    Child::Inline(i) => i,
                    Child::Block(_) => unreachable!(),
                })
                .collect();
            let (kind, children) =
                if has_content(&items) { (BoxKind::Inline(items), Vec::new()) } else { (BoxKind::Block, out_of_flow(items)) };
            return LayoutBox { node: Some(n), attrs: self.attrs(n, &style), style, kind, children, link, order: 0 };
        }
        let kids = self.block_level_children(children, &style, false);
        LayoutBox { node: Some(n), attrs: self.attrs(n, &style), style, kind: BoxKind::Block, children: kids, link, order: 0 }
    }

    /// Wraps runs of inline children in anonymous blocks.
    fn block_level_children(&self, children: Vec<Child>, style: &Arc<ComputedStyle>, flex_container: bool) -> Vec<LayoutBox> {
        let mut out = Vec::new();
        let mut run: Vec<InlineItem> = Vec::new();
        // White space alone makes no flex item, even where it is preserved.
        let shows = |items: &[InlineItem]| {
            let blank = |i: &InlineItem| match i {
                InlineItem::Text { text, .. } => text.chars().all(char::is_whitespace),
                _ => false,
            };
            has_content(items) && !(flex_container && items.iter().all(blank))
        };
        let flush = |run: &mut Vec<InlineItem>, out: &mut Vec<LayoutBox>| {
            if !run.is_empty() {
                let items = std::mem::take(run);
                if shows(&items) {
                    out.push(LayoutBox {
                        node: None,
                        attrs: Attrs::NONE,
                        style: self.anonymous.borrow_mut().get(style),
                        kind: BoxKind::Inline(items),
                        children: Vec::new(),
                        link: None,
                        order: 0,
                    });
                } else {
                    out.append(&mut out_of_flow(items));
                }
            }
        };
        // Boxes out of flow don't end the lines around them: absolutely positioned ones are
        // in the run (or beside it, in flex containers and tables), floats go before it.
        let mut absolute: Vec<LayoutBox> = Vec::new();
        // Cells, rows and row groups outside a table get one of their own, together with
        // the ones next to them (CSS 2.2 §17.2.1).
        let in_table = matches!(style.display, Display::Table | Display::InlineTable | Display::TableRow) || is_row_group(style.display);
        let loose = |b: &LayoutBox| {
            !in_table
                && !flex_container
                && (matches!(b.kind, BoxKind::TableCell | BoxKind::TableRow)
                    || matches!(b.kind, BoxKind::Block) && is_row_group(b.style.display))
        };
        // The boxes of such a table, and the white space after them.
        let mut table: (Vec<LayoutBox>, Vec<InlineItem>) = Default::default();
        let end_table = |table: &mut (Vec<LayoutBox>, Vec<InlineItem>), run: &mut Vec<InlineItem>, out: &mut Vec<LayoutBox>| {
            if !table.0.is_empty() {
                let mut s = ComputedStyle::inherit(style);
                s.display = Display::Table;
                let children = in_cells(std::mem::take(&mut table.0), &s);
                let (style, kind) = (Arc::new(s), BoxKind::Table);
                let mut b = LayoutBox { node: None, attrs: Attrs::NONE, style, kind, children, link: None, order: 0 };
                if b.style.border_collapse {
                    crate::collapse::collapse(&mut b);
                }
                out.push(b);
            }
            run.append(&mut table.1);
        };
        for c in children {
            match c {
                Child::Inline(InlineItem::Atomic { lbox, .. })
                    if lbox.is_out_of_flow() && (flex_container || in_table || !table.0.is_empty()) =>
                {
                    absolute.push(*lbox)
                }
                Child::Inline(i) => {
                    let blank = matches!(&i, InlineItem::Text { text, .. } if text.chars().all(char::is_whitespace));
                    if blank && !table.0.is_empty() {
                        table.1.push(i);
                        continue;
                    }
                    end_table(&mut table, &mut run, &mut out);
                    run.push(i);
                }
                Child::Block(b) if b.is_out_of_flow() => absolute.push(b),
                Child::Block(b) if b.is_float() && !flex_container => {
                    end_table(&mut table, &mut run, &mut out);
                    out.push(b);
                }
                Child::Block(b) if loose(&b) => {
                    if table.0.is_empty() {
                        flush(&mut run, &mut out);
                        out.append(&mut absolute);
                    }
                    table.1.clear();
                    table.0.push(b);
                }
                Child::Block(b) => {
                    end_table(&mut table, &mut run, &mut out);
                    flush(&mut run, &mut out);
                    out.append(&mut absolute);
                    out.push(b);
                }
            }
        }
        end_table(&mut table, &mut run, &mut out);
        flush(&mut run, &mut out);
        out.append(&mut absolute);
        out
    }
}

/// The size of a picture that is `w` by `h` px within its limits in px, of the same shape as
/// far as they let it.
fn within(s: &ComputedStyle, w: f32, h: f32) -> (f32, f32) {
    let px = |l: LP| (l.percent == 0.0).then_some(l.px);
    let border = |w: f32, st: BorderStyle| if st == BorderStyle::None { 0.0 } else { w };
    let (p, bw, bs) = (&s.padding, &s.border_width, &s.border_style);
    let (edges_w, edges_h) = match s.box_sizing {
        BoxSizing::ContentBox => (0.0, 0.0),
        BoxSizing::BorderBox => (
            p.left.px + p.right.px + border(bw.left, bs.left) + border(bw.right, bs.right),
            p.top.px + p.bottom.px + border(bw.top, bs.top) + border(bw.bottom, bs.bottom),
        ),
    };
    let least = |l: LPA, edges: f32| l.lp().and_then(px).map_or(0.0, |l| (l - edges).max(0.0));
    let (min_w, min_h) = (least(s.min_width, edges_w), least(s.min_height, edges_h));
    let max_w = s.max_width.lp().and_then(px).map_or(f32::INFINITY, |l| (l - edges_w).max(0.0)).max(min_w);
    let max_h = s.max_height.and_then(px).map_or(f32::INFINITY, |l| (l - edges_h).max(0.0)).max(min_h);
    // How much larger or smaller each side wants it.
    let (by_w, by_h) = (w.clamp(min_w, max_w) / w, h.clamp(min_h, max_h) / h);
    let by = match (by_w < 1.0, by_h < 1.0) {
        (true, _) | (_, true) if by_w <= 1.0 && by_h <= 1.0 => by_w.min(by_h),
        (false, false) => by_w.max(by_h),
        // One is too large while the other is too small: it can't keep its shape.
        _ => return (w.clamp(min_w, max_w), h.clamp(min_h, max_h)),
    };
    ((w * by).clamp(min_w, max_w), (h * by).clamp(min_h, max_h))
}

#[cfg(test)]
mod size_tests {
    use super::*;

    #[test]
    fn limits_in_px_keep_the_shape_of_a_picture() {
        let of = |f: &dyn Fn(&mut ComputedStyle)| {
            let mut s = ComputedStyle::inherit(&ComputedStyle::initial());
            f(&mut s);
            within(&s, 200.0, 80.0)
        };
        assert_eq!(of(&|_| {}), (200.0, 80.0));
        // The logo of gov.br.
        assert_eq!(of(&|s| s.max_height = Some(LP::px(40.0))), (100.0, 40.0));
        assert_eq!(of(&|s| s.max_width = LPA::Lp(LP::px(50.0))), (50.0, 20.0));
        assert_eq!(of(&|s| s.min_height = LPA::Lp(LP::px(160.0))), (400.0, 160.0));
        let both = |s: &mut ComputedStyle| (s.max_width, s.min_height) = (LPA::Lp(LP::px(100.0)), LPA::Lp(LP::px(90.0)));
        assert_eq!(of(&both), (100.0, 90.0), "it can't");
    }
}

/// The boxes among items that make no line.
fn out_of_flow(items: Vec<InlineItem>) -> Vec<LayoutBox> {
    items.into_iter().filter_map(|i| if let InlineItem::Atomic { lbox, .. } = i { Some(*lbox) } else { None }).collect()
}

fn is_row_group(d: Display) -> bool {
    matches!(d, Display::TableRowGroup | Display::TableHeaderGroup | Display::TableFooterGroup)
}

/// The children of a table, row group or row (`parent`), with what has no place there in
/// cells of its own: `<figure style="display: table"><img>` (CSS Tables 3 §2.2). Cells
/// outside a row make one by themselves in layout.
fn in_cells(kids: Vec<LayoutBox>, parent: &ComputedStyle) -> Vec<LayoutBox> {
    let in_row = parent.display == Display::TableRow;
    let belongs = |b: &LayoutBox| match (&b.kind, b.style.display) {
        (BoxKind::Replaced(_), _) => false,
        (BoxKind::TableCell, _) => true,
        (BoxKind::TableRow, _) | (_, Display::TableCaption | Display::TableColumn | Display::TableColumnGroup) => !in_row,
        (_, d) => !in_row && is_row_group(d),
    };
    if kids.iter().all(|b| belongs(b) || b.is_out_of_flow()) {
        return kids;
    }
    let cell = |children: Vec<LayoutBox>| {
        let mut style = ComputedStyle::inherit(parent);
        style.display = Display::TableCell;
        LayoutBox { node: None, attrs: Attrs::NONE, style: Arc::new(style), kind: BoxKind::TableCell, children, link: None, order: 0 }
    };
    let (mut out, mut run) = (Vec::new(), Vec::new());
    for b in kids {
        if belongs(&b) {
            // What is out of flow makes no cell.
            if run.iter().all(LayoutBox::is_out_of_flow) {
                out.append(&mut run);
            } else {
                out.push(cell(std::mem::take(&mut run)));
            }
            out.push(b);
        } else {
            run.push(b);
        }
    }
    if run.iter().all(LayoutBox::is_out_of_flow) {
        out.append(&mut run);
    } else {
        out.push(cell(run));
    }
    out
}

/// Whether inline content would produce anything visible (not just collapsible spaces).
fn has_content(items: &[InlineItem]) -> bool {
    items.iter().any(|i| match i {
        InlineItem::Text { text, style, .. } => {
            use oxide_css::style::WhiteSpace;
            match style.white_space {
                WhiteSpace::Pre | WhiteSpace::PreWrap | WhiteSpace::BreakSpaces => !text.is_empty(),
                _ => text.chars().any(|c| !c.is_whitespace()),
            }
        }
        InlineItem::Atomic { lbox, .. } => !lbox.is_out_of_flow(),
        InlineItem::Break { .. } => true,
        InlineItem::Start { style, .. } => {
            style.background().a > 0 || style.border_width.left > 0.0 || style.padding.left.px > 0.0 || style.padding.right.px > 0.0
        }
        InlineItem::End { .. } => false,
    })
}

/// What a text run under `node` hits: nothing with `pointer-events: none`.
fn hit_of(style: &ComputedStyle, link: Option<NodeId>, node: NodeId) -> Hit {
    if style.pointer_events == oxide_css::style::PointerEvents::None {
        Hit { link: None, node: None }
    } else {
        Hit { link, node: Some(node) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use oxide_css::{StyleContext, compute_styles, parse_stylesheet};

    fn tree(html: &str, css: &str) -> LayoutBox {
        let doc = oxide_html::parse(html);
        let sheet = parse_stylesheet(css);
        let styles = compute_styles(&doc, &[&sheet], &StyleContext::default());
        build(&doc, &styles, &FormState::default(), &|_| None, &mut Default::default()).unwrap()
    }

    fn body(root: &LayoutBox) -> &LayoutBox {
        root.children.iter().find(|c| c.node.is_some()).unwrap()
    }

    #[test]
    fn anonymous_blocks_wrap_inline_runs() {
        let root = tree("<body>text <b>bold</b><div>block</div> tail</body>", "");
        let body = body(&root);
        assert!(matches!(body.kind, BoxKind::Block));
        assert_eq!(body.children.len(), 3);
        assert!(body.children[0].node.is_none() && matches!(body.children[0].kind, BoxKind::Inline(_)));
        assert!(matches!(body.children[1].kind, BoxKind::Inline(_)));
        assert!(body.children[2].node.is_none());
    }

    #[test]
    fn display_none_and_whitespace_only_runs_vanish() {
        let root = tree("<body>\n  <div>a</div>\n  <p hidden>x</p>\n  <script>1</script>\n</body>", "");
        assert_eq!(body(&root).children.len(), 1);
    }

    #[test]
    fn inline_blocks_and_images_are_atomic() {
        let root = tree("<body><p>a <span style='display:inline-block'>b</span> <img width=10 height=20></p></body>", "");
        let p = &body(&root).children[0];
        let BoxKind::Inline(items) = &p.kind else { panic!() };
        let atomics = items.iter().filter(|i| matches!(i, InlineItem::Atomic { .. })).count();
        assert_eq!(atomics, 2);
    }

    #[test]
    fn generated_content_creates_break_opportunities() {
        let root = tree(
            "<body><ul class=h><li>a</li><li>b</li></ul></body>",
            ".h li { display: inline } .h li::after { content: \" · \" } .h li:last-child::after { content: none }",
        );
        let ul = &body(&root).children[0];
        let BoxKind::Inline(items) = &ul.kind else { panic!() };
        let texts: Vec<&str> = items
            .iter()
            .filter_map(|i| match i {
                InlineItem::Text { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(texts, ["a", " · ", "b"]);
    }

    #[test]
    fn block_in_inline_is_blockified_and_links_propagate() {
        let root = tree("<body><a href='/x'><div>in</div></a></body>", "");
        let a = &body(&root).children[0];
        assert!(a.link.is_some());
        assert!(matches!(a.kind, BoxKind::Block));
    }
}
