//! The cascade: from DOM + stylesheets to a [`ComputedStyle`] per element.
//!
//! 1. Rules are bucketed by their subject's id / class / tag (like Servo's SelectorMap),
//!    with media queries evaluated once up front.
//! 2. The tree is styled level by level, the elements of a level in parallel (rayon):
//!    selectors are matched, and each element's declarations are sorted by origin,
//!    importance, specificity and source order; custom properties and `var()` are
//!    resolved, shorthands expanded, and values computed against the parent.
//! 3. When something changes, [`restyle`] does that only for the elements it can affect.

#[cfg(test)]
mod control_tests;
pub mod resolve;
pub mod restyle;
pub mod svg;

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, OnceLock};

use oxide_html::{Atom, Document, NodeId};
use smallvec::SmallVec;

use crate::color::ColorScheme;
use crate::container::{self, Around, Container, ContainerType, Sizes};
use crate::features;
use crate::look::{self, Look, TextLook};
use crate::paint::Layers;
use crate::parser::{
    Block, ComponentValue as CV, Condition, Declaration, Rule, Stylesheet, Within, parse_style_attribute, parse_stylesheet,
};
use crate::selector::{Ancestors, ElementState, PseudoElement, Selector};
use crate::tokenizer::Token;
use crate::usual::Usual;
use crate::values::{
    self, ColorValue, ContentSize, LengthContext, LengthPercentage as LP, LengthPercentageAuto as LPA, Rgba, keyword, significant,
};

// ---------------------------------------------------------------------------------------
// Computed values

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Display {
    None,
    Block,
    #[default]
    Inline,
    InlineBlock,
    FlowRoot,
    Flex,
    InlineFlex,
    Grid,
    InlineGrid,
    ListItem,
    Table,
    InlineTable,
    TableRowGroup,
    TableHeaderGroup,
    TableFooterGroup,
    TableRow,
    TableCell,
    TableColumnGroup,
    TableColumn,
    TableCaption,
    Contents,
}

impl Display {
    pub fn is_inline_level(self) -> bool {
        matches!(self, Display::Inline | Display::InlineBlock | Display::InlineFlex | Display::InlineGrid | Display::InlineTable)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Display::None => "none",
            Display::Block => "block",
            Display::Inline => "inline",
            Display::InlineBlock => "inline-block",
            Display::FlowRoot => "flow-root",
            Display::Flex => "flex",
            Display::InlineFlex => "inline-flex",
            Display::Grid => "grid",
            Display::InlineGrid => "inline-grid",
            Display::ListItem => "list-item",
            Display::Table => "table",
            Display::InlineTable => "inline-table",
            Display::TableRowGroup => "table-row-group",
            Display::TableHeaderGroup => "table-header-group",
            Display::TableFooterGroup => "table-footer-group",
            Display::TableRow => "table-row",
            Display::TableCell => "table-cell",
            Display::TableColumnGroup => "table-column-group",
            Display::TableColumn => "table-column",
            Display::TableCaption => "table-caption",
            Display::Contents => "contents",
        }
    }

    fn blockify(self) -> Self {
        match self {
            Display::Inline | Display::InlineBlock => Display::Block,
            Display::InlineFlex => Display::Flex,
            Display::InlineGrid => Display::Grid,
            Display::InlineTable => Display::Table,
            Display::TableRowGroup
            | Display::TableHeaderGroup
            | Display::TableFooterGroup
            | Display::TableRow
            | Display::TableCell
            | Display::TableColumnGroup
            | Display::TableColumn
            | Display::TableCaption => Display::Block,
            d => d,
        }
    }
}

macro_rules! keyword_enum {
    ($name:ident { $($variant:ident = $kw:literal),+ $(,)? } default $default:ident) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
        pub enum $name { $($variant),+ }
        impl Default for $name { fn default() -> Self { $name::$default } }
        impl $name {
            pub fn parse(kw: &str) -> Option<Self> {
                match kw { $($kw => Some($name::$variant),)+ _ => None }
            }
            pub fn as_str(self) -> &'static str {
                match self { $($name::$variant => $kw),+ }
            }
        }
    };
}

pub(crate) use keyword_enum;

keyword_enum!(Position { Static = "static", Relative = "relative", Absolute = "absolute", Fixed = "fixed", Sticky = "sticky" } default Static);
keyword_enum!(Float { None = "none", Left = "left", Right = "right" } default None);
keyword_enum!(Clear { None = "none", Left = "left", Right = "right", Both = "both" } default None);
keyword_enum!(BoxSizing { ContentBox = "content-box", BorderBox = "border-box" } default ContentBox);
keyword_enum!(BorderStyle {
    None = "none", Hidden = "hidden", Solid = "solid", Dashed = "dashed", Dotted = "dotted", Double = "double",
    Groove = "groove", Ridge = "ridge", Inset = "inset", Outset = "outset",
} default None);
keyword_enum!(BgRepeat { Repeat = "repeat", No = "no-repeat", Space = "space", Round = "round" } default Repeat);
keyword_enum!(BgBox { Border = "border-box", Padding = "padding-box", Content = "content-box", Text = "text" } default Border);
keyword_enum!(BgAttachment { Scroll = "scroll", Fixed = "fixed", Local = "local" } default Scroll);
keyword_enum!(ObjectFit { Fill = "fill", Contain = "contain", Cover = "cover", None = "none", ScaleDown = "scale-down" } default Fill);

impl ObjectFit {
    /// The size at which a picture of size `own` is shown in a box of size `room`.
    pub fn size(self, own: (f32, f32), room: (f32, f32)) -> (f32, f32) {
        if !(own.0 > 0.0 && own.1 > 0.0) {
            return room;
        }
        let (x, y) = (room.0 / own.0, room.1 / own.1);
        let k = match self {
            ObjectFit::Fill => return room,
            ObjectFit::Contain => x.min(y),
            ObjectFit::Cover => x.max(y),
            ObjectFit::None => 1.0,
            ObjectFit::ScaleDown => x.min(y).min(1.0),
        };
        (own.0 * k, own.1 * k)
    }
}

/// `aspect-ratio`.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct AspectRatio {
    /// What has a ratio of its own (a picture) keeps that.
    pub auto: bool,
    pub ratio: Option<(f32, f32)>,
}

impl AspectRatio {
    pub const AUTO: Self = Self { auto: true, ratio: None };

    /// Width over height. A ratio of or to nothing is none.
    pub fn value(&self) -> Option<f32> {
        let (w, h) = self.ratio?;
        Some(w / h).filter(|r| r.is_finite() && *r > 1e-6 && w > 0.0 && h > 0.0)
    }

    fn parse(v: &[CV]) -> Option<Self> {
        let mut parts: Vec<&CV> = significant(v).collect();
        let is_auto = |c: Option<&&CV>| c.is_some_and(|c| c.ident().is_some_and(|i| i.eq_ignore_ascii_case("auto")));
        let auto = if is_auto(parts.first()) {
            parts.remove(0);
            true
        } else {
            is_auto(parts.last()) && parts.pop().is_some()
        };
        let number = |c: &CV| values::number(std::slice::from_ref(c)).filter(|n| *n >= 0.0);
        let ratio = match parts.as_slice() {
            [] if auto => None,
            [w] => Some((number(w)?, 1.0)),
            [w, CV::Token(Token::Delim('/')), h] => Some((number(w)?, number(h)?)),
            _ => return None,
        };
        Some(Self { auto, ratio })
    }
}

keyword_enum!(Overflow { Visible = "visible", Hidden = "hidden", Clip = "clip", Scroll = "scroll", Auto = "auto" } default Visible);
keyword_enum!(Cursor {
    Auto = "auto", Default = "default", None = "none", Pointer = "pointer", Text = "text", VerticalText = "vertical-text",
    Help = "help", Wait = "wait", Progress = "progress", Crosshair = "crosshair", Move = "move", Grab = "grab",
    AllScroll = "all-scroll", Cell = "cell", Copy = "copy", Alias = "alias", NoDrop = "no-drop", ContextMenu = "context-menu",
    NResize = "n-resize", SResize = "s-resize", EResize = "e-resize", WResize = "w-resize", NeResize = "ne-resize",
    NwResize = "nw-resize", SeResize = "se-resize", SwResize = "sw-resize", NeswResize = "nesw-resize", NwseResize = "nwse-resize",
    Grabbing = "grabbing", NotAllowed = "not-allowed", ColResize = "col-resize", RowResize = "row-resize",
    EwResize = "ew-resize", NsResize = "ns-resize", ZoomIn = "zoom-in", ZoomOut = "zoom-out",
} default Auto);
keyword_enum!(Visibility { Visible = "visible", Hidden = "hidden", Collapse = "collapse" } default Visible);
keyword_enum!(PointerEvents { Auto = "auto", None = "none" } default Auto);
keyword_enum!(UserSelect { Auto = "auto", Text = "text", None = "none", All = "all" } default Auto);

/// SVG `fill` (inherited). Oxide applies it to an inline `<svg>`'s root, so icons coloured
/// with `fill: currentColor` on a wrapper element (YouTube's) take the text colour.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum Fill {
    /// Not set anywhere: SVG's own default (black, or the element's `fill` attribute).
    #[default]
    Initial,
    None,
    Color(ColorValue),
}
keyword_enum!(FontStyle { Normal = "normal", Italic = "italic", Oblique = "oblique" } default Normal);
keyword_enum!(TextAlign {
    Start = "start", End = "end", Left = "left", Right = "right", Center = "center", Justify = "justify",
    WebkitCenter = "-webkit-center", MatchParent = "match-parent",
} default Start);
keyword_enum!(TextTransform { None = "none", Uppercase = "uppercase", Lowercase = "lowercase", Capitalize = "capitalize" } default None);
keyword_enum!(WhiteSpace {
    Normal = "normal", Pre = "pre", Nowrap = "nowrap", PreWrap = "pre-wrap", PreLine = "pre-line", BreakSpaces = "break-spaces",
} default Normal);
pub use crate::counters::ListStyleType;
keyword_enum!(ListStylePosition { Outside = "outside", Inside = "inside" } default Outside);
keyword_enum!(FlexDirection { Row = "row", RowReverse = "row-reverse", Column = "column", ColumnReverse = "column-reverse" } default Row);
keyword_enum!(FlexWrap { Nowrap = "nowrap", Wrap = "wrap", WrapReverse = "wrap-reverse" } default Nowrap);
keyword_enum!(Alignment {
    Normal = "normal", Stretch = "stretch", FlexStart = "flex-start", FlexEnd = "flex-end", Center = "center",
    Baseline = "baseline", Start = "start", End = "end", SelfStart = "self-start", SelfEnd = "self-end",
    SpaceBetween = "space-between", SpaceAround = "space-around", SpaceEvenly = "space-evenly",
    Left = "left", Right = "right", Auto = "auto",
} default Normal);
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum VerticalAlign {
    #[default]
    Baseline,
    Top,
    Middle,
    Bottom,
    TextTop,
    TextBottom,
    Sub,
    Super,
    /// So far above the baseline; percentages are of the line height.
    Raised(LP),
}

impl VerticalAlign {
    const WORDS: [(&str, Self); 8] = [
        ("baseline", Self::Baseline),
        ("top", Self::Top),
        ("middle", Self::Middle),
        ("bottom", Self::Bottom),
        ("text-top", Self::TextTop),
        ("text-bottom", Self::TextBottom),
        ("sub", Self::Sub),
        ("super", Self::Super),
    ];

    fn parse(kw: &str) -> Option<Self> {
        Self::WORDS.iter().find(|w| w.0 == kw).map(|w| w.1)
    }

    /// The word for it; `None` for a length.
    pub fn word(self) -> Option<&'static str> {
        Self::WORDS.iter().find(|w| w.1 == self).map(|w| w.0)
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum LineHeight {
    Normal,
    Number(f32),
    Px(f32),
}

impl LineHeight {
    pub fn resolve(self, font_size: f32) -> f32 {
        match self {
            LineHeight::Normal => font_size * 1.2,
            LineHeight::Number(n) => font_size * n,
            LineHeight::Px(p) => p,
        }
    }
}

pub const DECORATION_UNDERLINE: u8 = 1;
pub const DECORATION_OVERLINE: u8 = 2;
pub const DECORATION_LINE_THROUGH: u8 = 4;

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Sides<T> {
    pub top: T,
    pub right: T,
    pub bottom: T,
    pub left: T,
}

impl<T: Copy> Sides<T> {
    pub const fn all(v: T) -> Self {
        Sides { top: v, right: v, bottom: v, left: v }
    }

    fn set(&mut self, side: usize, v: T) {
        match side {
            0 => self.top = v,
            1 => self.right = v,
            2 => self.bottom = v,
            _ => self.left = v,
        }
    }
}

///
/// An element holds what it sets and shares the rest with its parent: sites define
/// thousands at the root, and any number of elements set a few more.
#[derive(Debug, Default)]
pub struct CustomProperties {
    /// `None`: back to the initial value.
    own: HashMap<String, Option<Arc<Vec<CV>>>>,
    /// The same for those that `@property` keeps to the element itself.
    single: HashMap<String, Option<Arc<Vec<CV>>>>,
    /// What the page says about them.
    registered: Option<Arc<Registered>>,
    inherited: Option<Arc<CustomProperties>>,
}

/// The `@property` rules of a page, by the names they are about.
pub type Registered = HashMap<String, Arc<Registration>>;

/// What an `@property` rule says.
#[derive(Debug, Clone, PartialEq)]
pub struct Registration {
    pub inherits: bool,
    pub initial: Option<Arc<Vec<CV>>>,
}

impl Registration {
    /// (Values aren't held against the `syntax`.)
    pub fn parse(decls: &[Declaration]) -> Option<Self> {
        let of = |name: &str| decls.iter().rev().find(|d| d.name == name).map(|d| &d.value);
        let syntax = match significant(of("syntax")?).collect::<Vec<_>>()[..] {
            [CV::Token(Token::String(s))] => s.trim().to_string(),
            _ => return None,
        };
        let inherits = match keyword(of("inherits")?).as_deref() {
            Some("true") => true,
            Some("false") => false,
            _ => return None,
        };
        let initial = of("initial-value").filter(|v| !has_var(v)).cloned();
        (initial.is_some() || syntax == "*").then(|| Self { inherits, initial: initial.map(Arc::new) })
    }
}

/// Compared level by level: chains are long, and mostly shared.
impl PartialEq for CustomProperties {
    fn eq(&self, other: &Self) -> bool {
        let (mut a, mut b) = (self, other);
        loop {
            if std::ptr::eq(a, b) {
                return true;
            }
            if a.own != b.own || a.single != b.single || a.registered != b.registered {
                return false;
            }
            (a, b) = match (&a.inherited, &b.inherited) {
                (Some(x), Some(y)) => (x, y),
                (None, None) => return true,
                _ => return false,
            };
        }
    }
}

/// A chain is as long as the page is deep: dropped one by one, not each inside the other.
impl Drop for CustomProperties {
    fn drop(&mut self) {
        let mut next = self.inherited.take();
        while let Some(mut p) = next.and_then(Arc::into_inner) {
            next = p.inherited.take();
        }
    }
}

impl CustomProperties {
    /// Up to this many are copied to a child that sets its own, so that a deep tree
    /// doesn't make a long chain to look through.
    const COPIED: usize = 32;

    /// What a child of `parent` that sets some starts from.
    fn inherit(parent: &Arc<Self>) -> Self {
        let mut new = Self::with(parent.registered.clone());
        (new.own, new.inherited) = match &parent.inherited {
            Some(p) if parent.own.len() <= Self::COPIED => (parent.own.clone(), Some(p.clone())),
            _ => (HashMap::new(), Some(parent.clone())),
        };
        new
    }

    /// Those of a page before any is set.
    pub(crate) fn with(registered: Option<Arc<Registered>>) -> Self {
        Self { own: HashMap::new(), single: HashMap::new(), inherited: None, registered }
    }

    fn registration(&self, name: &str) -> Option<&Registration> {
        self.registered.as_ref()?.get(name).map(|r| &**r)
    }

    fn set(&mut self, name: &str, value: Option<Arc<Vec<CV>>>) {
        let single = self.registration(name).is_some_and(|r| !r.inherits);
        let map = if single { &mut self.single } else { &mut self.own };
        map.insert(name.to_string(), value);
    }

    pub fn get(&self, name: &str) -> Option<&Arc<Vec<CV>>> {
        let r = self.registration(name);
        let initial = r.and_then(|r| r.initial.as_ref());
        if r.is_some_and(|r| !r.inherits) {
            return self.single.get(name).and_then(Option::as_ref).or(initial);
        }
        let mut at = Some(self);
        while let Some(c) = at {
            if let Some(v) = c.own.get(name) {
                return v.as_ref().or(initial);
            }
            at = c.inherited.as_deref();
        }
        initial
    }

    #[cfg(test)]
    pub(crate) fn set_for_test(&mut self, name: &str, value: &str) {
        self.own.insert(name.into(), Some(Arc::new(crate::parser::parse_values(value))));
    }

    /// How many the element sets itself (some of its ancestors' may count too).
    pub fn own_len(&self) -> usize {
        self.own.len()
    }
}

/// Elements nested deeper than this have no style, and so aren't shown. The parser doesn't
/// nest them this deep, but scripts can. Layout and painting recurse: see [`STACK_SIZE`].
pub const MAX_DEPTH: u16 = 1000;

/// The largest font size there is, in px (as in Chrome and Firefox).
const MAX_FONT_SIZE: f32 = 10_000.0;

/// For threads that style, lay out or paint pages: enough for [`MAX_DEPTH`] levels of the
/// layout that takes most, and for dropping the results. Only what's used takes memory.
pub const STACK_SIZE: usize = 64 << 20;

/// Gives the threads that match selectors room for deep pages too. Once, before any
/// styling (later calls change nothing).
pub fn start_threads() {
    let _ = rayon::ThreadPoolBuilder::new().stack_size(STACK_SIZE / 4).thread_name(|i| format!("oxide-style-{i}")).build_global();
}

/// Computed values for one element. Lengths are in CSS px; percentages are kept for layout.
#[derive(Debug, Clone, PartialEq)]
pub struct ComputedStyle {
    /// What few elements set ([`Rare`]); its fields are read and written as ones of this.
    pub rare: Usual<Rare>,
    /// It took a value from its parent (`inherit`) that isn't inherited by itself.
    pub(crate) inherits_more: bool,
    /// How deep the element is in the tree ([`MAX_DEPTH`]).
    pub depth: u16,
    /// See [`crate::look`].
    pub look: Usual<Look>,
    pub text_look: Usual<TextLook>,
    pub letters: Usual<features::Letters>,
    /// `appearance: auto`: a control may look as the browser wants it.
    pub appearance: bool,
    /// And does: the page says nothing of its background and borders.
    pub native: bool,
    /// Its font size is in a unit that doesn't go by fonts: it stays for `monospace`.
    pub(crate) font_absolute: bool,
    /// The painter moves or fades it (set by [`crate::animate`], not by the cascade).
    pub composited: Option<crate::animate::Composited>,
    pub display: Display,
    /// What is in it are items of a flex container or a grid: it is one, or it is in one and
    /// has no box itself (`display: contents`).
    pub(crate) holds_items: bool,
    pub position: Position,
    /// Out of flow, it would be in a line otherwise (`display` doesn't tell any more).
    pub from_line: bool,
    pub float: Float,
    pub clear: Clear,
    pub inset: Sides<LPA>,
    pub z_index: Option<i32>,

    pub box_sizing: BoxSizing,
    pub width: LPA,
    pub height: LPA,
    pub min_width: LPA,
    pub min_height: LPA,
    /// `Auto`: none.
    pub max_width: LPA,
    pub max_height: Option<LP>,
    pub margin: Sides<LPA>,
    pub padding: Sides<LP>,
    pub border_width: Sides<f32>,
    pub border_style: Sides<BorderStyle>,
    pub border_color: Sides<ColorValue>,
    /// top-left, top-right, bottom-right, bottom-left
    pub border_radius: [LP; 4],
    pub cursor: Cursor,
    pub overflow_x: Overflow,
    pub overflow_y: Overflow,
    pub opacity: f32,
    pub visibility: Visibility,
    /// `pointer-events: none` boxes aren't hit by the pointer (SVG's other values act as `auto`).
    pub pointer_events: PointerEvents,
    pub user_select: UserSelect,
    /// `scroll-behavior: smooth`: what scripts and links scroll moves there.
    pub scroll_smooth: bool,
    /// In something `inert`: nothing the pointer can reach, whatever else is said.
    pub inert: bool,
    pub fill: Fill,

    pub color: Rgba,
    pub background_color: ColorValue,
    /// How a picture sits in its box.
    pub object_fit: ObjectFit,
    pub object_position: (LP, LP),
    pub aspect_ratio: AspectRatio,
    pub color_scheme: ColorScheme,
    /// How much larger it is by its `zoom` and those around it. Its lengths have that already.
    pub zoom: f32,
    /// It is shown dark: its scheme, and what the user wants.
    pub dark: bool,
    /// `box-shadow` layers, outermost first (empty: none).
    pub box_shadow: Usual<[crate::paint::Shadow]>,
    /// `transition-*` and `animation-*` (not inherited). Shared: most elements have none.
    pub motion: Usual<crate::motion::Motion>,

    pub font_family: Arc<Vec<String>>,
    pub font_size: f32,
    pub font_weight: u16,
    pub font_style: FontStyle,
    pub line_height: LineHeight,
    pub text_align: TextAlign,
    pub text_decoration_line: u8,
    pub text_decoration_color: ColorValue,
    pub text_transform: TextTransform,
    pub text_indent: LP,
    pub white_space: WhiteSpace,
    /// `overflow-wrap: break-word | anywhere` (or `word-wrap`): a word too long for its
    /// line may break anywhere.
    pub overflow_wrap: bool,
    /// Only `anywhere`: that counts for how narrow the text can be, too.
    pub wrap_anywhere: bool,
    /// `text-wrap: balance`: lines about as long as each other.
    pub text_balance: bool,
    /// `word-break: break-all`: words may break between any two characters.
    pub word_break_all: bool,
    /// `text-overflow: ellipsis`.
    pub text_ellipsis: bool,
    /// `-webkit-line-clamp`: lines shown before an ellipsis (only in a vertical
    /// `display: -webkit-box`, as the Compatibility standard has it).
    pub line_clamp: Option<u32>,
    /// `display: -webkit-box`, the old flexbox, and `-webkit-box-orient: vertical`.
    pub legacy_box: bool,
    pub legacy_box_vertical: bool,
    pub letter_spacing: f32,
    pub word_spacing: f32,
    pub vertical_align: VerticalAlign,
    pub list_style_type: ListStyleType,
    pub list_style_position: ListStylePosition,
    /// Horizontal `border-spacing` between table cells, in px.
    pub border_spacing: f32,
    /// `border-collapse: collapse`.
    /// Where a modal dialog (or its backdrop) is in the top layer; 0 for everything else.
    pub top_layer: u8,
    pub border_collapse: bool,
    /// `caption-side: bottom`: a table's caption is below its rows.
    pub caption_bottom: bool,
    /// `table-layout: fixed`: the first row alone decides the columns.
    pub table_layout_fixed: bool,

    pub flex_direction: FlexDirection,
    pub flex_wrap: FlexWrap,
    pub flex_grow: f32,
    pub flex_shrink: f32,
    pub flex_basis: LPA,
    pub order: i32,
    pub justify_content: Alignment,
    pub align_items: Alignment,
    pub align_self: Alignment,
    pub align_content: Alignment,
    pub justify_items: Alignment,
    pub justify_self: Alignment,

    /// `break-inside: avoid`.
    pub break_inside_avoid: bool,
    /// `None`: `normal`.
    pub row_gap: Option<LP>,
    pub column_gap: Option<LP>,

    pub custom: Arc<CustomProperties>,
    pub container_type: ContainerType,
    /// The containers its children can ask about ([`crate::container`]).
    pub(crate) containers: Option<Arc<Container>>,
}

/// The fields of a style that few elements set. A style reaches them as its own, and has a
/// copy of them only once one is written.
#[derive(Debug, Clone, PartialEq)]
pub struct Rare {
    /// The least and the most `width` allows by itself (`min()`, `max()`, `clamp()`).
    width_limits: (Option<LP>, Option<LP>),
    /// How many `ch` are in its `width`, `min-width`, `max-width` and `flex-basis`, which have
    /// half an `em` for each.
    pub(crate) in_ch: [f32; 4],
    pub outline_width: f32,
    pub outline_style: BorderStyle,
    pub outline_color: ColorValue,
    pub outline_offset: f32,
    /// What SVG properties are declared on this very element.
    pub svg: svg::Declared,
    /// There are as many layers as images; the first is on top.
    pub background_image: Layers<Option<crate::paint::ImageSource>>,
    pub background_size: Layers<BgSize>,
    /// (x, y) offsets of the image within the box.
    pub background_position: Layers<(LP, LP)>,
    /// Across and down.
    pub background_repeat: Layers<(BgRepeat, BgRepeat)>,
    /// What the images are placed in, and what cuts them off (and the colour, for the last).
    pub background_origin: Layers<BgBox>,
    pub background_clip: Layers<BgBox>,
    pub background_attachment: Layers<BgAttachment>,
    /// `mask-image`: the image's alpha masks the element's background colour.
    pub mask_image: Option<crate::paint::ImageSource>,
    pub mask_size: BgSize,
    pub mask_position: (LP, LP),
    pub mask_repeat: (BgRepeat, BgRepeat),
    /// `transform`; its origin is further down.
    pub transform: Option<crate::transform::Functions>,
    /// The `translate`, `rotate` (in degrees) and `scale` properties, applied around
    /// `transform`.
    pub translate: Option<(LP, LP)>,
    pub rotate: Option<f32>,
    pub scale: Option<(f32, f32)>,
    pub transform_origin: (LP, LP),
    /// For a `::backdrop`: whose it is.
    pub backdrop_of: Option<NodeId>,
    // Grid containers and items.
    pub grid_template_columns: Usual<[crate::grid::TrackEntry]>,
    pub grid_template_rows: Usual<[crate::grid::TrackEntry]>,
    pub grid_template_areas: Option<Arc<crate::grid::GridAreas>>,
    pub grid_auto_columns: Usual<[crate::grid::Track]>,
    pub grid_auto_rows: Usual<[crate::grid::Track]>,
    pub grid_auto_flow: crate::grid::Flow,
    pub grid_row_start: crate::grid::GridLine,
    pub grid_row_end: crate::grid::GridLine,
    pub grid_column_start: crate::grid::GridLine,
    pub grid_column_end: crate::grid::GridLine,
    /// Text in columns: how many, and how wide at the least. Without either there are none.
    pub column_count: Option<u32>,
    pub column_width: Option<f32>,
    pub column_rule_width: f32,
    pub column_rule_style: BorderStyle,
    pub column_rule_color: ColorValue,
    /// `column-fill: auto`: one after the other, not all as long.
    pub column_fill_auto: bool,
    /// `column-span: all`.
    pub column_span_all: bool,
    /// Generated content (`::before`/`::after`); `None` for `normal`/`none`.
    pub content: Option<Arc<[crate::counters::Part]>>,
    pub counter_reset: crate::counters::Changes,
    pub counter_increment: crate::counters::Changes,
    pub counter_set: crate::counters::Changes,
    /// `None`: none.
    pub container_name: Option<Arc<[String]>>,
}

impl std::ops::Deref for ComputedStyle {
    type Target = Rare;

    fn deref(&self) -> &Rare {
        &self.rare
    }
}

impl std::ops::DerefMut for ComputedStyle {
    fn deref_mut(&mut self) -> &mut Rare {
        self.rare.make_mut()
    }
}

impl crate::usual::HasUsual for Rare {
    fn usual() -> &'static Self {
        static USUAL: std::sync::LazyLock<Rare> = std::sync::LazyLock::new(Rare::initial);
        &USUAL
    }
}

impl ComputedStyle {
    /// The addresses of its background and mask images, and those in its generated content.
    pub fn image_urls(&self) -> impl Iterator<Item = &str> {
        let content = self.content.iter().flat_map(|c| c.iter());
        let content = content.filter_map(|p| if let crate::counters::Part::Image(u) = p { Some(&**u) } else { None });
        self.background_image.iter().chain([&self.mask_image]).flatten().filter_map(|i| i.url().map(|u| &**u)).chain(content)
    }

    /// `translate`, `rotate`, `scale` and `transform`, as one.
    pub fn whole_transform(&self) -> Option<crate::transform::Transform> {
        use crate::transform::Transform;
        let translate = self.translate.map(|(x, y)| Transform::translate(x, y));
        let scale = self.scale.map(|(x, y)| Transform::scale(x, y));
        let all = [translate, self.rotate.map(Transform::rotate), scale, self.transform.as_ref().map(|t| t.whole())];
        all.into_iter().flatten().reduce(Transform::then_inside)
    }

    /// What its text is painted in.
    pub fn text_color(&self) -> Rgba {
        self.text_look.fill.map_or(self.color, |c| self.resolve_color(c))
    }

    /// The gradient that masks all of it, if that is its mask.
    pub fn faded(&self) -> Option<&Arc<crate::paint::Gradient>> {
        let whole = match self.mask_size {
            BgSize::Explicit(w, h) => [w, h].iter().all(|l| l.lp().is_none_or(|l| l.px == 0.0 && l.percent == 100.0)),
            _ => true,
        };
        match self.mask_image.as_ref()? {
            crate::paint::ImageSource::Gradient(g)
                if whole && matches!(g.shape, crate::paint::GradientShape::Linear { .. }) && !g.repeating =>
            {
                Some(g)
            }
            _ => None,
        }
    }

    /// What its `filter` does, if that is anything.
    pub fn filtered(&self) -> Option<look::Filtered> {
        if self.look.filter.is_none() && self.look.blend == look::Blend::Normal {
            return None;
        }
        let all = look::Filtered::of(self.look.filter.as_deref().unwrap_or_default(), self.color);
        let all = look::Filtered { blend: self.look.blend, ..all };
        (all != look::Filtered::NOTHING).then_some(all)
    }

    /// What `backdrop-filter` does to what is behind it.
    pub fn behind(&self) -> Option<look::Filtered> {
        Some(look::Filtered::of(self.look.backdrop_filter.as_ref()?, self.color))
    }

    /// Whether what is out of the flow in it is placed in it for one of those.
    pub fn holds_by_filter(&self) -> bool {
        self.look.filter.is_some() && self.filtered().is_some() || self.look.backdrop_filter.is_some()
    }

    /// Whether any of those says something.
    pub fn is_transformed(&self) -> bool {
        self.transform.is_some() || self.translate.is_some() || self.rotate.is_some() || self.scale.is_some()
    }

    /// Initial values (CSS "initial" for every property).
    pub fn initial() -> Self {
        Self::initial_with(Arc::new(vec!["serif".into()]), Arc::default())
    }

    /// [`Self::initial`] with what every element takes from its parent and would be made for
    /// nothing otherwise.
    fn initial_with(font_family: Arc<Vec<String>>, custom: Arc<CustomProperties>) -> Self {
        ComputedStyle {
            rare: Usual::USUAL,
            inherits_more: false,
            depth: 0,
            composited: None,
            look: Usual::USUAL,
            text_look: Usual::USUAL,
            letters: Usual::USUAL,
            appearance: false,
            native: false,
            font_absolute: false,
            display: Display::Inline,
            holds_items: false,
            position: Position::Static,
            from_line: false,
            float: Float::None,
            clear: Clear::None,
            inset: Sides::all(LPA::Auto),
            z_index: None,
            box_sizing: BoxSizing::ContentBox,
            width: LPA::Auto,
            height: LPA::Auto,
            min_width: LPA::Auto,
            min_height: LPA::Auto,
            max_width: LPA::Auto,
            max_height: None,
            margin: Sides::all(LPA::ZERO),
            padding: Sides::all(LP::ZERO),
            border_width: Sides::all(3.0),
            border_style: Sides::all(BorderStyle::None),
            border_color: Sides::all(ColorValue::CurrentColor),
            cursor: Cursor::Auto,
            border_radius: [LP::ZERO; 4],
            overflow_x: Overflow::Visible,
            overflow_y: Overflow::Visible,
            opacity: 1.0,
            visibility: Visibility::Visible,
            pointer_events: PointerEvents::Auto,
            user_select: UserSelect::Auto,
            scroll_smooth: false,
            inert: false,
            fill: Fill::Initial,
            motion: Usual::USUAL,
            color: Rgba::BLACK,
            background_color: ColorValue::Rgba(Rgba::TRANSPARENT),
            object_fit: ObjectFit::Fill,
            object_position: (LP { px: 0.0, percent: 50.0 }, LP { px: 0.0, percent: 50.0 }),
            aspect_ratio: AspectRatio::AUTO,
            color_scheme: ColorScheme::default(),
            zoom: 1.0,
            dark: false,
            box_shadow: Usual::USUAL,
            font_family,
            font_size: 16.0,
            font_weight: 400,
            font_style: FontStyle::Normal,
            line_height: LineHeight::Normal,
            text_align: TextAlign::Start,
            text_decoration_line: 0,
            text_decoration_color: ColorValue::CurrentColor,
            text_transform: TextTransform::None,
            text_indent: LP::ZERO,
            white_space: WhiteSpace::Normal,
            overflow_wrap: false,
            wrap_anywhere: false,
            text_balance: false,
            text_ellipsis: false,
            line_clamp: None,
            legacy_box: false,
            legacy_box_vertical: false,
            word_break_all: false,
            letter_spacing: 0.0,
            word_spacing: 0.0,
            vertical_align: VerticalAlign::Baseline,
            list_style_type: ListStyleType::Disc,
            list_style_position: ListStylePosition::Outside,
            border_spacing: 0.0,
            top_layer: 0,
            border_collapse: false,
            caption_bottom: false,
            table_layout_fixed: false,
            flex_direction: FlexDirection::Row,
            flex_wrap: FlexWrap::Nowrap,
            flex_grow: 0.0,
            flex_shrink: 1.0,
            flex_basis: LPA::Auto,
            order: 0,
            justify_content: Alignment::Normal,
            align_items: Alignment::Normal,
            align_self: Alignment::Auto,
            align_content: Alignment::Normal,
            justify_items: Alignment::Normal,
            justify_self: Alignment::Auto,
            break_inside_avoid: false,
            row_gap: None,
            column_gap: None,
            custom,
            container_type: ContainerType::Normal,
            containers: None,
        }
    }

    /// Initial values for non-inherited properties, parent's for inherited ones.
    pub fn inherit(parent: &ComputedStyle) -> Self {
        let mut s = Self::initial_with(parent.font_family.clone(), parent.custom.clone());
        s.visibility = parent.visibility;
        s.pointer_events = parent.pointer_events;
        // (What `auto` comes to.)
        s.user_select = if parent.user_select == UserSelect::Text { UserSelect::Auto } else { parent.user_select };
        s.inert = parent.inert;
        s.fill = parent.fill;
        s.text_look = parent.text_look.clone();
        s.letters = parent.letters.clone();
        s.font_absolute = parent.font_absolute;
        s.cursor = parent.cursor;
        s.color = parent.color;
        s.font_size = parent.font_size;
        s.font_weight = parent.font_weight;
        s.font_style = parent.font_style;
        s.line_height = parent.line_height;
        s.text_align = parent.text_align;
        s.text_transform = parent.text_transform;
        s.text_indent = parent.text_indent;
        s.white_space = parent.white_space;
        s.overflow_wrap = parent.overflow_wrap;
        s.wrap_anywhere = parent.wrap_anywhere;
        s.text_balance = parent.text_balance;
        s.word_break_all = parent.word_break_all;
        s.letter_spacing = parent.letter_spacing;
        s.word_spacing = parent.word_spacing;
        s.list_style_type = parent.list_style_type.clone();
        s.list_style_position = parent.list_style_position;
        s.border_spacing = parent.border_spacing;
        s.border_collapse = parent.border_collapse;
        s.caption_bottom = parent.caption_bottom;
        s.color_scheme = parent.color_scheme;
        s.zoom = parent.zoom;
        s.dark = parent.dark;
        s.containers = parent.containers.clone();
        s
    }

    /// Whether widths of it go by how wide a "0" is.
    pub fn goes_by_letters(&self) -> bool {
        self.in_ch != [0.0; 4]
    }

    /// Gives it the widths it has if a "0" is `zero` px wide.
    pub fn with_zero(&mut self, zero: f32) {
        let more = zero - 0.5 * self.font_size;
        let of = std::mem::take(&mut self.in_ch);
        for (l, n) in [&mut self.width, &mut self.min_width, &mut self.max_width, &mut self.flex_basis].into_iter().zip(of) {
            if let LPA::Lp(l) = l
                && l.px != 0.0
            {
                l.px = (l.px + n * more).max(0.0);
            }
        }
    }

    /// What a `rem` is if this is the root: its `zoom` comes with what is measured in it.
    pub(crate) fn rem(&self) -> f32 {
        self.font_size / self.zoom
    }

    /// What it inherited gets as large as its `zoom` says.
    fn zoom_by(&mut self, by: f32) {
        let zoom = (self.zoom * by).clamp(0.01, 100.0);
        let by = zoom / self.zoom;
        if by == 1.0 {
            return;
        }
        self.zoom = zoom;
        self.font_size *= by;
        self.letter_spacing *= by;
        self.word_spacing *= by;
        self.border_spacing *= by;
        self.text_indent.px *= by;
        if let LineHeight::Px(p) = &mut self.line_height {
            *p *= by;
        }
    }

    pub fn resolve_color(&self, c: ColorValue) -> Rgba {
        match c {
            ColorValue::Rgba(c) => c,
            ColorValue::CurrentColor => self.color,
        }
    }

    pub fn background(&self) -> Rgba {
        self.resolve_color(self.background_color)
    }

    pub fn line_height_px(&self) -> f32 {
        self.line_height.resolve(self.font_size)
    }
}

/// Writes a value only where it is another one: what few elements set is
/// copied for the element at the first write to it (`Rare`, `Usual`).
macro_rules! put {
    ($field:expr, $val:expr) => {{
        let value = $val;
        if $field != value {
            $field = value;
        }
    }};
}

/// Copies one longhand from `src` (for `inherit` / `initial` / `unset`).
fn copy_longhand(name: &str, dst: &mut ComputedStyle, src: &ComputedStyle) -> bool {
    macro_rules! copy {
        ($($n:literal => $($f:ident).+ $([$i:literal])?),* $(,)?) => {
            match name {
                $($n => { put!(dst.$($f).+ $([$i])?, src.$($f).+ $([$i])?.clone()); true })*
                _ => false,
            }
        };
    }
    if let Some(done) = copy_look(name, dst, src) {
        return done;
    }
    if svg::is_property(name) {
        let mut new = dst.svg.clone();
        svg::copy(&mut new, name, &src.svg);
        put!(dst.svg, new);
        if name == "fill" {
            dst.fill = src.fill;
        }
        return true;
    }
    copy!(
        "display" => display, "position" => position, "float" => float, "clear" => clear,
        "top" => inset.top, "right" => inset.right, "bottom" => inset.bottom, "left" => inset.left,
        "z-index" => z_index, "box-sizing" => box_sizing, "height" => height,
        "min-width" => min_width, "min-height" => min_height, "max-width" => max_width, "max-height" => max_height,
        "margin-top" => margin.top, "margin-right" => margin.right, "margin-bottom" => margin.bottom, "margin-left" => margin.left,
        "padding-top" => padding.top, "padding-right" => padding.right, "padding-bottom" => padding.bottom, "padding-left" => padding.left,
        "border-top-width" => border_width.top, "border-right-width" => border_width.right,
        "border-bottom-width" => border_width.bottom, "border-left-width" => border_width.left,
        "border-top-style" => border_style.top, "border-right-style" => border_style.right,
        "border-bottom-style" => border_style.bottom, "border-left-style" => border_style.left,
        "border-top-color" => border_color.top, "border-right-color" => border_color.right,
        "border-bottom-color" => border_color.bottom, "border-left-color" => border_color.left,
        "overflow-x" => overflow_x, "overflow-y" => overflow_y, "opacity" => opacity, "visibility" => visibility, "pointer-events" => pointer_events,
        "border-top-left-radius" => border_radius[0], "border-top-right-radius" => border_radius[1],
        "border-bottom-right-radius" => border_radius[2], "border-bottom-left-radius" => border_radius[3],
        "user-select" => user_select, "-webkit-user-select" => user_select, "scroll-behavior" => scroll_smooth,
        "color" => color, "background-color" => background_color, "background-image" => background_image,
        "background-size" => background_size, "background-position" => background_position,
        "background-repeat" => background_repeat, "background-origin" => background_origin,
        "background-clip" => background_clip, "background-attachment" => background_attachment,
        "object-fit" => object_fit, "object-position" => object_position, "aspect-ratio" => aspect_ratio,
        "color-scheme" => color_scheme, "mask-image" => mask_image, "mask-size" => mask_size,
        "mask-position" => mask_position, "mask-repeat" => mask_repeat,
        "box-shadow" => box_shadow, "transform" => transform, "translate" => translate, "rotate" => rotate, "scale" => scale, "transform-origin" => transform_origin,
        "transition" => motion, "transition-property" => motion, "transition-duration" => motion, "transition-delay" => motion,
        "animation" => motion, "animation-name" => motion, "animation-duration" => motion, "animation-delay" => motion,
        "animation-iteration-count" => motion,
        "container-type" => container_type, "container-name" => container_name,
        "font-family" => font_family, "font-weight" => font_weight, "font-style" => font_style,
        "line-height" => line_height, "text-align" => text_align, "text-decoration-line" => text_decoration_line,
        "text-decoration-color" => text_decoration_color, "text-transform" => text_transform, "text-indent" => text_indent,
        "white-space" => white_space, "overflow-wrap" => overflow_wrap, "word-wrap" => overflow_wrap, "text-wrap" => text_balance, "text-wrap-style" => text_balance, "word-break" => word_break_all, "letter-spacing" => letter_spacing, "word-spacing" => word_spacing,
        "vertical-align" => vertical_align, "list-style-type" => list_style_type, "list-style-position" => list_style_position,
        "border-spacing" => border_spacing, "border-collapse" => border_collapse, "caption-side" => caption_bottom, "table-layout" => table_layout_fixed, "outline-width" => outline_width, "outline-style" => outline_style,
        "outline-color" => outline_color, "outline-offset" => outline_offset, "cursor" => cursor,
        "flex-direction" => flex_direction, "flex-wrap" => flex_wrap, "flex-grow" => flex_grow, "flex-shrink" => flex_shrink,
        "flex-basis" => flex_basis, "order" => order, "text-overflow" => text_ellipsis, "-webkit-line-clamp" => line_clamp, "-webkit-box-orient" => legacy_box_vertical, "justify-content" => justify_content, "align-items" => align_items,
        "align-self" => align_self, "align-content" => align_content, "justify-items" => justify_items, "justify-self" => justify_self,
        "grid-template-columns" => grid_template_columns, "grid-template-rows" => grid_template_rows,
        "grid-template-areas" => grid_template_areas, "grid-auto-columns" => grid_auto_columns, "grid-auto-rows" => grid_auto_rows,
        "grid-auto-flow" => grid_auto_flow, "grid-row-start" => grid_row_start, "grid-row-end" => grid_row_end,
        "grid-column-start" => grid_column_start, "grid-column-end" => grid_column_end, "row-gap" => row_gap, "column-gap" => column_gap,
        "column-count" => column_count, "column-width" => column_width, "column-fill" => column_fill_auto, "column-span" => column_span_all,
        "column-rule-width" => column_rule_width, "column-rule-style" => column_rule_style, "column-rule-color" => column_rule_color,
        "break-inside" => break_inside_avoid, "content" => content,
        "counter-reset" => counter_reset, "counter-increment" => counter_increment, "counter-set" => counter_set,
    )
}

/// The same for what is in [`crate::look`], and what has two parts.
fn copy_look(name: &str, dst: &mut ComputedStyle, src: &ComputedStyle) -> Option<bool> {
    macro_rules! copy {
        ($which:ident: $($f:ident),+) => {
            if $(dst.$which.$f != src.$which.$f)||+ {
                let to = dst.$which.make_mut();
                $(to.$f = src.$which.$f.clone();)+
            }
        };
    }
    match name {
        "font-size" => (dst.font_size, dst.font_absolute) = (src.font_size, src.font_absolute),
        "width" => (dst.width, dst.width_limits) = (src.width, src.width_limits),
        "appearance" => dst.appearance = src.appearance,
        "background-position-x" | "background-position-y" => {
            let x = name.ends_with('x');
            put!(dst.background_position, one_axis(&dst.background_position, &src.background_position, x));
        }
        "text-shadow" => copy!(text_look: shadows),
        "-webkit-text-fill-color" => copy!(text_look: fill),
        "text-underline-offset" => copy!(text_look: underline_offset),
        "accent-color" => copy!(text_look: accent),
        "caret-color" => copy!(text_look: caret),
        "font-feature-settings" => copy!(letters: settings),
        "font-kerning" => copy!(letters: kerning),
        "font-variant-caps" => copy!(letters: caps),
        "font-variant-ligatures" => copy!(letters: ligatures),
        "font-variant-numeric" => copy!(letters: numeric),
        "font-variant-position" => copy!(letters: position),
        "text-decoration-style" => copy!(look: line_style),
        "text-decoration-thickness" => copy!(look: line_width),
        "clip-path" => copy!(look: clip_path),
        "clip" => copy!(look: clip),
        "filter" => copy!(look: filter),
        "backdrop-filter" => copy!(look: backdrop_filter),
        "mix-blend-mode" => copy!(look: blend),
        "isolation" => copy!(look: isolated),
        "scrollbar-width" => copy!(look: scrollbar),
        "backface-visibility" => copy!(look: backface_hidden),
        "transform-style" => copy!(look: keeps_space),
        _ => return None,
    }
    Some(true)
}

/// `a` with the places across (or down) of `b`.
fn one_axis(a: &Layers<(LP, LP)>, b: &Layers<(LP, LP)>, x: bool) -> Layers<(LP, LP)> {
    let n = a.iter().count().max(b.iter().count());
    let all = (0..n).map(|i| if x { (b.get(i).0, a.get(i).1) } else { (a.get(i).0, b.get(i).1) });
    Layers::of(all.collect()).unwrap_or_else(|| a.clone())
}

fn is_inherited(name: &str) -> bool {
    matches!(
        name,
        "visibility"
            | "text-shadow"
            | "-webkit-text-fill-color"
            | "text-underline-offset"
            | "accent-color"
            | "caret-color"
            | "pointer-events"
            | "overflow-wrap"
            | "text-wrap"
            | "text-wrap-mode"
            | "text-wrap-style"
            | "word-wrap"
            | "word-break"
            | "color"
            | "font-family"
            | "font-size"
            | "font-weight"
            | "font-style"
            | "font-feature-settings"
            | "font-kerning"
            | "font-variant-caps"
            | "font-variant-ligatures"
            | "font-variant-numeric"
            | "font-variant-position"
            | "line-height"
            | "text-align"
            | "text-transform"
            | "text-indent"
            | "white-space"
            | "letter-spacing"
            | "word-spacing"
            | "list-style-type"
            | "list-style-position"
            | "border-spacing"
            | "border-collapse"
            | "caption-side"
            | "color-scheme"
            | "cursor"
    )
}

// ---------------------------------------------------------------------------------------
// Shorthands

fn sides_expand(v: &[CV]) -> Option<[Vec<CV>; 4]> {
    let parts: Vec<&CV> = significant(v).collect();
    let one = |c: &CV| vec![c.clone()];
    Some(match parts.as_slice() {
        [a] => [one(a), one(a), one(a), one(a)],
        [a, b] => [one(a), one(b), one(a), one(b)],
        [a, b, c] => [one(a), one(b), one(c), one(b)],
        [a, b, c, d] => [one(a), one(b), one(c), one(d)],
        _ => return None,
    })
}

const SIDES: [&str; 4] = ["top", "right", "bottom", "left"];

/// What `grid` sets; `grid-template` only the first three.
const GRID: &[&str] =
    &["grid-template-rows", "grid-template-columns", "grid-template-areas", "grid-auto-rows", "grid-auto-columns", "grid-auto-flow"];

/// `background` and `mask`. `Some` without anything: not valid.
fn background_shorthand(v: &[CV], is_mask: bool) -> Option<Vec<(String, Vec<CV>)>> {
    let mut color = ident_cv("transparent");
    // The image, position, size, repeat, origin, clip and attachment of each layer.
    let mut lists: [Vec<CV>; 7] = Default::default();
    let mut layers = v.split(|c| matches!(c, CV::Token(Token::Comma))).peekable();
    let mut count = 0;
    while let Some(layer) = layers.next() {
        count += 1;
        if count > crate::paint::MAX_LAYERS && layers.peek().is_some() {
            continue;
        }
        let mut parts: [Vec<CV>; 7] = Default::default();
        let [image, position, size, repeat, origin, clip, attachment] = &mut parts;
        let mut after_slash = false;
        for c in significant(layer) {
            let word = c.ident().map(str::to_ascii_lowercase);
            let is_length = match c {
                CV::Token(Token::Dimension(..) | Token::Percentage(_) | Token::Number(_)) => true,
                CV::Function { name, .. } => matches!(name.as_str(), "calc" | "min" | "max" | "clamp"),
                _ => false,
            };
            let is_image = match c {
                CV::Token(Token::Url(_)) => true,
                // (`image-set()` is valid but not shown.)
                CV::Function { name, .. } => name == "url" || name == "image-set" || name.ends_with("gradient"),
                _ => false,
            };
            match word.as_deref() {
                None if is_image => image.push(c.clone()),
                None if matches!(c, CV::Token(Token::Delim('/'))) => after_slash = true,
                None if is_length && after_slash => size.push(c.clone()),
                None if is_length => position.push(c.clone()),
                Some("repeat" | "no-repeat" | "repeat-x" | "repeat-y" | "space" | "round") => repeat.push(c.clone()),
                Some("cover" | "contain" | "auto") if after_slash => size.push(c.clone()),
                Some("left" | "right" | "top" | "bottom" | "center") => position.push(c.clone()),
                Some("scroll" | "fixed" | "local") => attachment.push(c.clone()),
                // One box is for both, of two the first is the origin.
                Some("border-box" | "padding-box" | "content-box") => match origin.is_empty() {
                    true => (*origin, *clip) = (vec![c.clone()], vec![c.clone()]),
                    false => *clip = vec![c.clone()],
                },
                Some("none") => {}
                Some("text") if is_mask => {}
                Some("text") => *clip = vec![c.clone()],
                Some("alpha" | "luminance" | "match-source" | "add" | "subtract" | "intersect" | "exclude" | "no-clip") if is_mask => {}
                // Only the last layer has a colour.
                _ if !is_mask && layers.peek().is_none() && values::color_from(c).is_some() => color = vec![c.clone()],
                // Unknown component: the whole declaration is invalid.
                _ => return Some(Vec::new()),
            }
        }
        if image.len() > 1 {
            return Some(Vec::new());
        }
        if count > crate::paint::MAX_LAYERS {
            // (The last is only read for the colour.)
            continue;
        }
        let or = ["none", "left", "auto", "repeat", "padding-box", "border-box", "scroll"];
        for ((list, part), or) in lists.iter_mut().zip(parts).zip(or) {
            if count > 1 {
                list.push(CV::Token(Token::Comma));
            }
            // (A space between: some of them are read as text again.)
            for (i, c) in if part.is_empty() { initial_part(or) } else { part }.into_iter().enumerate() {
                if i > 0 {
                    list.push(CV::Token(Token::Whitespace));
                }
                list.push(c);
            }
        }
    }
    let [image, position, size, repeat, origin, clip, attachment] = lists;
    let named = |list: Vec<(&str, Vec<CV>)>| list.into_iter().map(|(n, v)| (n.to_owned(), v)).collect();
    Some(if is_mask {
        named(vec![("mask-image", image), ("mask-position", position), ("mask-size", size), ("mask-repeat", repeat)])
    } else {
        named(vec![
            ("background-color", color),
            ("background-image", image),
            ("background-position", position),
            ("background-size", size),
            ("background-repeat", repeat),
            ("background-origin", origin),
            ("background-clip", clip),
            ("background-attachment", attachment),
        ])
    })
}

/// What a part of `background` is when it isn't said. (`left` alone would be in the middle
/// of the height.)
fn initial_part(word: &str) -> Vec<CV> {
    if word == "left" { [ident_cv("left"), ident_cv("top")].concat() } else { ident_cv(word) }
}

/// `0%` where that is something else than `0`: it comes to nothing, but it is a share.
pub const NO_SHARE: LP = LP { px: 0.0, percent: f32::MIN_POSITIVE };

/// Expands a shorthand into longhands; `None` if `name` is not a shorthand.
fn expand(name: &str, v: &[CV], wide: Option<&str>) -> Option<Vec<(String, Vec<CV>)>> {
    let longhands: &[&str] = match name {
        "all" if wide.is_some() => crate::serialize::PROPERTIES,
        "all" => return Some(Vec::new()),
        "container" => &["container-name", "container-type"],
        "outline" => &["outline-width", "outline-style", "outline-color"],
        "column-rule" => &["column-rule-width", "column-rule-style", "column-rule-color"],
        "columns" => &["column-width", "column-count"],
        "margin" => &["margin-top", "margin-right", "margin-bottom", "margin-left"],
        "padding" => &["padding-top", "padding-right", "padding-bottom", "padding-left"],
        "inset" => &["top", "right", "bottom", "left"],
        "border-width" => &["border-top-width", "border-right-width", "border-bottom-width", "border-left-width"],
        "border-style" => &["border-top-style", "border-right-style", "border-bottom-style", "border-left-style"],
        "border-color" => &["border-top-color", "border-right-color", "border-bottom-color", "border-left-color"],
        "overflow" => &["overflow-x", "overflow-y"],
        "gap" | "grid-gap" => &["row-gap", "column-gap"],
        "grid-row-gap" => &["row-gap"],
        "grid-column-gap" => &["column-gap"],
        "grid-row" => &["grid-row-start", "grid-row-end"],
        "grid-column" => &["grid-column-start", "grid-column-end"],
        "grid-area" => &["grid-row-start", "grid-column-start", "grid-row-end", "grid-column-end"],
        "grid-template" => &GRID[..3],
        "grid" => GRID,
        "place-self" => &["align-self", "justify-self"],
        "flex-flow" => &["flex-direction", "flex-wrap"],
        "list-style" => &["list-style-type", "list-style-position"],
        "text-decoration" => &["text-decoration-line", "text-decoration-style", "text-decoration-color", "text-decoration-thickness"],
        "background" => &BACKGROUND,
        "mask" => &["mask-image", "mask-position", "mask-size", "mask-repeat"],
        "flex" => &["flex-grow", "flex-shrink", "flex-basis"],
        "font" => &["font-style", "font-weight", "font-size", "line-height", "font-family"],
        "font-variant" => &["font-variant-ligatures", "font-variant-caps", "font-variant-numeric", "font-variant-position"],
        "place-items" => &["align-items", "justify-items"],
        "place-content" => &["align-content", "justify-content"],
        "margin-block" => &["margin-top", "margin-bottom"],
        "margin-inline" => &["margin-left", "margin-right"],
        "padding-block" => &["padding-top", "padding-bottom"],
        "padding-inline" => &["padding-left", "padding-right"],
        "inset-inline" => &["left", "right"],
        "inset-block" => &["top", "bottom"],
        "border-inline-width" => &["border-left-width", "border-right-width"],
        "border-inline-style" => &["border-left-style", "border-right-style"],
        "border-inline-color" => &["border-left-color", "border-right-color"],
        "border-block-width" => &["border-top-width", "border-bottom-width"],
        "border-block-style" => &["border-top-style", "border-bottom-style"],
        "border-block-color" => &["border-top-color", "border-bottom-color"],
        "border-inline" | "border-block" => {
            let sides = if name == "border-inline" { ["border-left", "border-right"] } else { ["border-top", "border-bottom"] };
            return Some(sides.iter().filter_map(|s| expand(s, v, wide)).flatten().collect());
        }
        "border-radius" => {
            &["border-top-left-radius", "border-top-right-radius", "border-bottom-right-radius", "border-bottom-left-radius"]
        }
        "border" | "border-top" | "border-right" | "border-bottom" | "border-left" => &[],
        _ => return None,
    };
    if let Some(w) = wide {
        let kw = vec![CV::Token(Token::Ident(w.into()))];
        let names: Vec<String> =
            if longhands.is_empty() { border_longhands(name) } else { longhands.iter().map(|s| s.to_string()).collect() };
        return Some(names.into_iter().map(|n| (n, kw.clone())).collect());
    }
    let sig: Vec<&CV> = significant(v).collect();
    let pair = |a: &CV| vec![a.clone()];
    Some(match name {
        "container" => {
            let mut parts = v.split(|c| matches!(c, CV::Token(Token::Delim('/'))));
            let (names, kind) = (parts.next()?, parts.next());
            if parts.next().is_some() || container::parse_names(names).is_none() || kind.is_some_and(|k| ContainerType::parse(k).is_none())
            {
                return Some(Vec::new());
            }
            vec![
                ("container-name".into(), names.to_vec()),
                ("container-type".into(), kind.map_or_else(|| ident_cv("normal"), <[CV]>::to_vec)),
            ]
        }
        "columns" => {
            let (mut width, mut count) = (None, None);
            for c in sig {
                let to = match c {
                    CV::Token(Token::Number(n)) if *n != 0.0 => &mut count,
                    _ if c.ident().is_some_and(|k| k.eq_ignore_ascii_case("auto")) => continue,
                    _ => &mut width,
                };
                if to.replace(pair(c)).is_some() {
                    return Some(Vec::new());
                }
            }
            let or_auto = |v: Option<Vec<CV>>| v.unwrap_or_else(|| ident_cv("auto"));
            vec![("column-width".into(), or_auto(width)), ("column-count".into(), or_auto(count))]
        }
        "border-radius" => {
            // `a b c d [/ …]`: elliptical radii are reduced to their horizontal part.
            let across: Vec<CV> = v.iter().take_while(|c| !matches!(c, CV::Token(Token::Delim('/')))).cloned().collect();
            let Some(sides) = sides_expand(&across) else { return Some(Vec::new()) };
            let corners = ["top-left", "top-right", "bottom-right", "bottom-left"];
            corners.iter().zip(sides).map(|(c, v)| (format!("border-{c}-radius"), v)).collect()
        }
        "margin" | "padding" | "inset" | "border-width" | "border-style" | "border-color" => {
            let [t, r, b, l] = sides_expand(v)?;
            longhands.iter().map(|s| s.to_string()).zip([t, r, b, l]).collect()
        }
        "inset-inline"
        | "inset-block"
        | "border-inline-width"
        | "border-inline-style"
        | "border-inline-color"
        | "border-block-width"
        | "border-block-style"
        | "border-block-color"
        | "margin-block"
        | "margin-inline"
        | "padding-block"
        | "padding-inline"
        | "overflow"
        | "gap"
        | "grid-gap"
        | "place-content" => {
            let (a, b) = match sig.as_slice() {
                [a] => (pair(a), pair(a)),
                [a, b] => (pair(a), pair(b)),
                _ => return Some(Vec::new()),
            };
            vec![(longhands[0].into(), a), (longhands[1].into(), b)]
        }
        "place-items" | "place-self" => {
            let a = pair(sig.first()?);
            let b = sig.get(1).map_or_else(|| a.clone(), |b| pair(b));
            vec![(longhands[0].into(), a), (longhands[1].into(), b)]
        }
        "grid-template" | "grid" => {
            let values = crate::grid::shorthand(v, name == "grid").unwrap_or_default();
            longhands.iter().map(|s| s.to_string()).zip(values).collect()
        }
        "grid-row-gap" | "grid-column-gap" => vec![(longhands[0].into(), v.to_vec())],
        "grid-row" | "grid-column" | "grid-area" => {
            // Slash-separated; a missing end repeats a named start, else is `auto`.
            let parts = crate::grid::slash_parts(v);
            let mut out: Vec<(String, Vec<CV>)> = Vec::new();
            for (i, lh) in longhands.iter().enumerate() {
                let value: Vec<CV> = match parts.get(i) {
                    Some(p) if !p.is_empty() => p.iter().map(|c| (*c).clone()).collect(),
                    _ => {
                        // The value this one mirrors: start for ends; row-start for column-start.
                        let src = if longhands.len() == 4 && i == 1 { 0 } else { i.saturating_sub(longhands.len() / 2) };
                        match out.get(src).map(|(_, v)| v).filter(|_| src < i) {
                            Some(p)
                                if p.len() == 1
                                    && p[0].ident().is_some_and(|k| !k.eq_ignore_ascii_case("auto") && !k.eq_ignore_ascii_case("span")) =>
                            {
                                vec![p[0].clone()]
                            }
                            _ => vec![CV::Token(Token::Ident("auto".into()))],
                        }
                    }
                };
                out.push((lh.to_string(), value));
            }
            out
        }
        "flex-flow" => {
            let mut out = Vec::new();
            for c in sig {
                let kw = c.ident()?.to_ascii_lowercase();
                let target = if FlexDirection::parse(&kw).is_some() { "flex-direction" } else { "flex-wrap" };
                out.push((target.to_string(), pair(c)));
            }
            out
        }
        "list-style" => {
            let mut out = Vec::new();
            for c in sig {
                let kw = c.ident().map(str::to_ascii_lowercase);
                match kw.as_deref() {
                    Some("inside" | "outside") => out.push(("list-style-position".into(), pair(c))),
                    _ if ListStyleType::parse(c).is_some() => out.push(("list-style-type".into(), pair(c))),
                    _ => {} // list-style-image
                }
            }
            out
        }
        "text-decoration" => {
            let mut lines = Vec::new();
            let mut out: Vec<(String, Vec<CV>)> = vec![
                ("text-decoration-style".into(), ident_cv("solid")),
                ("text-decoration-color".into(), ident_cv("currentcolor")),
                ("text-decoration-thickness".into(), ident_cv("auto")),
            ];
            for c in sig {
                match c.ident().map(str::to_ascii_lowercase).as_deref() {
                    Some("underline" | "overline" | "line-through" | "none") => lines.push(c.clone()),
                    Some("solid" | "double" | "dotted" | "dashed" | "wavy") => out[0].1 = pair(c),
                    Some("auto" | "from-font" | "blink") => {}
                    _ if values::color_from(c).is_some() => out[1].1 = pair(c),
                    _ => out[2].1 = pair(c),
                }
            }
            out.push(("text-decoration-line".into(), if lines.is_empty() { vec![CV::Token(Token::Ident("none".into()))] } else { lines }));
            out
        }
        "background" | "mask" => background_shorthand(v, name == "mask")?,
        "flex" => {
            let none_of_it = || vec![CV::Token(Token::Percentage(0.0))];
            let num = |c: &CV| matches!(c, CV::Token(Token::Number(_)));
            // (The basis can come first as well.)
            let mut sig = sig;
            if sig.len() == 3 && !num(sig[0]) {
                sig.rotate_left(1);
            }
            let (g, s, b): (Vec<CV>, Vec<CV>, Vec<CV>) = match sig.as_slice() {
                // (`0%`, not `0`: where the size of the container isn't known, that is the
                // size of the contents.)
                [k] if k.ident().is_some_and(|i| i.eq_ignore_ascii_case("none")) => (num_cv(0.0), num_cv(0.0), ident_cv("auto")),
                [k] if k.ident().is_some_and(|i| i.eq_ignore_ascii_case("auto")) => (num_cv(1.0), num_cv(1.0), ident_cv("auto")),
                [g] if num(g) => (pair(g), num_cv(1.0), none_of_it()),
                [b] => (num_cv(1.0), num_cv(1.0), pair(b)),
                [g, s] if num(g) && num(s) => (pair(g), pair(s), none_of_it()),
                [g, b] | [b, g] if num(g) => (pair(g), num_cv(1.0), pair(b)),
                [g, s, b] => (pair(g), pair(s), pair(b)),
                _ => return Some(Vec::new()),
            };
            vec![("flex-grow".into(), g), ("flex-shrink".into(), s), ("flex-basis".into(), b)]
        }
        "font" => font_shorthand(v)?,
        "font-variant" => features::variants(v),
        "outline" | "column-rule" => {
            let (mut width, mut style, mut color) = (None, None, None);
            for c in sig {
                let kw = c.ident().map(str::to_ascii_lowercase);
                if kw.as_deref().is_some_and(|k| k == "auto" && name == "outline" || BorderStyle::parse(k).is_some()) {
                    style = Some(pair(c));
                } else if values::color_from(c).is_some() {
                    color = Some(pair(c));
                } else {
                    width = Some(pair(c));
                }
            }
            vec![
                (longhands[0].into(), width.unwrap_or_else(|| ident_cv("medium"))),
                (longhands[1].into(), style.unwrap_or_else(|| ident_cv("none"))),
                (longhands[2].into(), color.unwrap_or_else(|| ident_cv("currentcolor"))),
            ]
        }
        _ => {
            // border, border-<side>
            let mut width = None;
            let mut style = None;
            let mut color = None;
            for c in sig {
                let kw = c.ident().map(str::to_ascii_lowercase);
                if kw.as_deref().is_some_and(|k| BorderStyle::parse(k).is_some()) {
                    style = Some(pair(c));
                } else if kw.as_deref().is_some_and(|k| matches!(k, "thin" | "medium" | "thick"))
                    || matches!(c, CV::Token(Token::Dimension(..) | Token::Number(_)) | CV::Function { .. })
                        && values::color_from(c).is_none()
                {
                    width = Some(pair(c));
                } else if values::color_from(c).is_some() {
                    color = Some(pair(c));
                } else {
                    return Some(Vec::new());
                }
            }
            let sides: Vec<&str> = match name.strip_prefix("border-") {
                Some(side) => vec![side],
                None => SIDES.to_vec(),
            };
            let mut out = Vec::new();
            for side in sides {
                out.push((format!("border-{side}-width"), width.clone().unwrap_or_else(|| ident_cv("medium"))));
                out.push((format!("border-{side}-style"), style.clone().unwrap_or_else(|| ident_cv("none"))));
                out.push((format!("border-{side}-color"), color.clone().unwrap_or_else(|| ident_cv("currentcolor"))));
            }
            out
        }
    })
}

fn border_longhands(name: &str) -> Vec<String> {
    let sides: Vec<&str> = match name.strip_prefix("border-") {
        Some(side) => vec![side],
        None => SIDES.to_vec(),
    };
    sides.iter().flat_map(|s| ["width", "style", "color"].map(|p| format!("border-{s}-{p}"))).collect()
}

fn num_cv(n: f32) -> Vec<CV> {
    vec![CV::Token(Token::Number(n))]
}

fn ident_cv(s: &str) -> Vec<CV> {
    vec![CV::Token(Token::Ident(s.into()))]
}

/// `font: [style] [weight] size[/line-height] family`.
fn font_shorthand(v: &[CV]) -> Option<Vec<(String, Vec<CV>)>> {
    let sig: Vec<&CV> = significant(v).collect();
    // System fonts (`font: menu`) — map to inherit-ish defaults.
    if let [k] = sig.as_slice()
        && k.ident().is_some()
    {
        return Some(Vec::new());
    }
    let mut out = vec![
        ("font-style".to_string(), ident_cv("normal")),
        ("font-weight".to_string(), ident_cv("normal")),
        ("line-height".to_string(), ident_cv("normal")),
    ];
    let mut i = 0;
    while i < sig.len() {
        let c = sig[i];
        let kw = c.ident().map(str::to_ascii_lowercase);
        match kw.as_deref() {
            Some("italic" | "oblique") => out[0].1 = vec![c.clone()],
            Some("bold" | "bolder" | "lighter") => out[1].1 = vec![c.clone()],
            Some("normal" | "small-caps") => {}
            _ => {
                if let CV::Token(Token::Number(n)) = c
                    && *n >= 1.0
                    && *n <= 1000.0
                    && i + 1 < sig.len()
                {
                    out[1].1 = vec![c.clone()];
                    i += 1;
                    continue;
                }
                break;
            }
        }
        i += 1;
    }
    let size = sig.get(i)?;
    out.push(("font-size".into(), vec![(*size).clone()]));
    i += 1;
    if matches!(sig.get(i), Some(CV::Token(Token::Delim('/')))) {
        out[2].1 = vec![(*sig.get(i + 1)?).clone()];
        i += 2;
    }
    let family: Vec<CV> =
        v.iter().skip_while(|c| !std::ptr::eq(*c, sig.get(i).copied().unwrap_or(&CV::Token(Token::Whitespace)))).cloned().collect();
    if family.is_empty() {
        return None;
    }
    out.push(("font-family".into(), family));
    Some(out)
}

// ---------------------------------------------------------------------------------------
// Longhand application

const FONT_SIZE_KEYWORDS: &[(&str, f32)] = &[
    ("xx-small", 9.0),
    ("x-small", 10.0),
    ("small", 13.0),
    ("medium", 16.0),
    ("large", 18.0),
    ("x-large", 24.0),
    ("xx-large", 32.0),
    ("xxx-large", 48.0),
];

fn font_weight(v: &[CV], parent: u16) -> Option<u16> {
    if let Some(n) = values::number(v) {
        return (1.0..=1000.0).contains(&n).then_some(n as u16);
    }
    Some(match keyword(v)?.as_str() {
        "normal" => 400,
        "bold" => 700,
        "bolder" => match parent {
            0..=349 => 400,
            350..=549 => 700,
            _ => 900,
        },
        "lighter" => match parent {
            0..=549 => 100,
            550..=749 => 400,
            _ => 700,
        },
        _ => return None,
    })
}

fn font_family(v: &[CV]) -> Option<Vec<String>> {
    let mut out = Vec::new();
    for part in v.split(|c| matches!(c, CV::Token(Token::Comma))) {
        let sig: Vec<&CV> = significant(part).collect();
        match sig.as_slice() {
            [CV::Token(Token::String(s))] => out.push(s.clone()),
            idents if !idents.is_empty() => {
                let names: Option<Vec<&str>> = idents.iter().map(|c| c.ident()).collect();
                out.push(names?.join(" "));
            }
            _ => return None,
        }
    }
    (!out.is_empty()).then_some(out)
}

fn display(v: &[CV]) -> Option<Display> {
    let kws: Vec<String> = significant(v).map(|c| c.ident().map(str::to_ascii_lowercase)).collect::<Option<_>>()?;
    let kws: Vec<&str> = kws.iter().map(String::as_str).collect();
    Some(match kws.as_slice() {
        ["none"] => Display::None,
        ["block"] | ["block", "flow"] => Display::Block,
        ["inline"] | ["inline", "flow"] => Display::Inline,
        ["inline-block"] | ["inline", "flow-root"] => Display::InlineBlock,
        ["flow-root"] | ["block", "flow-root"] => Display::FlowRoot,
        ["flex"] | ["block", "flex"] | ["-webkit-box"] | ["-webkit-flex"] => Display::Flex,
        ["inline-flex"] | ["inline", "flex"] | ["-webkit-inline-box"] => Display::InlineFlex,
        ["grid"] | ["block", "grid"] => Display::Grid,
        ["inline-grid"] | ["inline", "grid"] => Display::InlineGrid,
        ["list-item"] | ["block", "flow", "list-item"] | ["list-item", "block"] => Display::ListItem,
        ["table"] => Display::Table,
        ["inline-table"] => Display::InlineTable,
        ["table-row-group"] => Display::TableRowGroup,
        ["table-header-group"] => Display::TableHeaderGroup,
        ["table-footer-group"] => Display::TableFooterGroup,
        ["table-row"] => Display::TableRow,
        ["table-cell"] => Display::TableCell,
        ["table-column-group"] => Display::TableColumnGroup,
        ["table-column"] => Display::TableColumn,
        ["table-caption"] => Display::TableCaption,
        ["contents"] => Display::Contents,
        _ => return None,
    })
}

fn border_width(v: &[CV], ctx: &LengthContext) -> Option<f32> {
    match keyword(v).as_deref() {
        Some("thin") => Some(1.0),
        Some("medium") => Some(3.0),
        Some("thick") => Some(5.0),
        _ => values::length_px(values::single(v)?, ctx).filter(|w| *w >= 0.0),
    }
}

fn side_index(s: &str) -> Option<usize> {
    SIDES.iter().position(|x| *x == s)
}

fn kw_enum<T>(v: &[CV], f: impl Fn(&str) -> Option<T>) -> Option<T> {
    f(&keyword(v)?)
}

/// Applies one longhand. Returns false if the value was invalid (declaration ignored).
/// How many `ch` are in a width.
fn in_ch(v: &[CV], ctx: &LengthContext) -> f32 {
    fn has(v: &[CV]) -> bool {
        v.iter().any(|c| match c {
            CV::Token(Token::Dimension(_, u)) => u.eq_ignore_ascii_case("ch"),
            CV::Function { args, .. } => has(args),
            CV::Block { contents, .. } => has(contents),
            _ => false,
        })
    }
    if !has(v) || ctx.font_size <= 0.0 {
        return 0.0;
    }
    let px = |ch: f32| {
        let ctx = LengthContext { ch, ..*ctx };
        limited(v, &ctx).0.and_then(LPA::lp).map_or(0.0, |l| l.px)
    };
    (px(1.0) - px(0.5)) / (0.5 * ctx.font_size)
}

fn apply(name: &str, v: &[CV], s: &mut ComputedStyle, parent: &ComputedStyle, ctx: &LengthContext) -> bool {
    if name.starts_with("transition") || name.starts_with("animation") {
        let mut m = (*s.motion).clone();
        if !crate::motion::apply(name, v, &mut m) {
            return false;
        }
        if m != *s.motion {
            s.motion = Usual::new(m);
        }
        return true;
    }
    let lp = |v: &[CV]| values::length_percentage(v, ctx);
    let lpa = |v: &[CV]| values::length_percentage_auto(v, ctx);
    macro_rules! set {
        ($field:expr, $val:expr) => {{
            match $val {
                Some(x) => {
                    put!($field, x);
                    true
                }
                None => false,
            }
        }};
    }
    // What is shared with other elements is copied only for another value.
    macro_rules! set_look {
        ($s:ident.$which:ident.$field:ident, $val:expr) => {{
            match $val {
                Some(x) => {
                    if $s.$which.$field != x {
                        $s.$which.make_mut().$field = x;
                    }
                    true
                }
                None => false,
            }
        }};
    }
    fn or_auto<T>(v: &[CV], of: impl Fn(&[CV]) -> Option<T>) -> Option<Option<T>> {
        if keyword(v).as_deref() == Some("auto") { Some(None) } else { of(v).map(Some) }
    }
    match name {
        "display" => {
            s.legacy_box = matches!(keyword(v).as_deref(), Some("-webkit-box" | "-webkit-inline-box"));
            set!(s.display, display(v))
        }
        "-webkit-box-orient" => set!(
            s.legacy_box_vertical,
            match keyword(v).as_deref() {
                Some("horizontal" | "inline-axis") => Some(false),
                Some("vertical" | "block-axis") => Some(true),
                _ => None,
            }
        ),
        "-webkit-line-clamp" => set!(
            s.line_clamp,
            match keyword(v).as_deref() {
                Some("none") => Some(None),
                _ => values::number(v).filter(|n| *n >= 1.0 && n.fract() == 0.0).map(|n| Some(n as u32)),
            }
        ),
        "text-overflow" => set!(
            s.text_ellipsis,
            match keyword(v).as_deref() {
                Some("clip") => Some(false),
                Some("ellipsis") => Some(true),
                _ => None,
            }
        ),
        "position" => set!(s.position, kw_enum(v, |k| Position::parse(k.trim_start_matches("-webkit-")))),
        "float" => set!(
            s.float,
            kw_enum(v, |k| Float::parse(match k {
                "inline-start" => "left",
                "inline-end" => "right",
                k => k,
            }))
        ),
        "clear" => set!(s.clear, kw_enum(v, Clear::parse)),
        "top" => set!(s.inset.top, lpa(v)),
        "right" => set!(s.inset.right, lpa(v)),
        "bottom" => set!(s.inset.bottom, lpa(v)),
        "left" => set!(s.inset.left, lpa(v)),
        "z-index" => {
            set!(s.z_index, if keyword(v).as_deref() == Some("auto") { Some(None) } else { values::number(v).map(|n| Some(n as i32)) })
        }
        "container-type" => set!(s.container_type, ContainerType::parse(v)),
        "container-name" => set!(s.container_name, container::parse_names(v).map(|n| Some(n).filter(|n| !n.is_empty()))),
        "box-sizing" => set!(s.box_sizing, kw_enum(v, BoxSizing::parse)),
        "width" | "inline-size" => {
            let (value, limits) = limited(v, ctx);
            if value.is_some() {
                put!(s.width_limits, limits);
                put!(s.in_ch[0], in_ch(v, ctx));
            }
            set!(s.width, value)
        }
        // (As high as there is room isn't done.)
        "height" | "block-size" => {
            set!(s.height, sizing(v, ctx).map(|l| if l == LPA::Content(ContentSize::Fill) { LPA::Auto } else { l }))
        }
        "min-width" | "min-inline-size" => {
            put!(s.in_ch[1], in_ch(v, ctx));
            set!(s.min_width, sizing(v, ctx))
        }
        "min-height" | "min-block-size" => set!(s.min_height, min_sizing(v, ctx)),
        "max-width" | "max-inline-size" => {
            put!(s.in_ch[2], in_ch(v, ctx));
            set!(
                s.max_width,
                match limited(v, ctx) {
                    _ if keyword(v).as_deref() == Some("none") => Some(LPA::Auto),
                    // (Boxes are seldom wider than what they are in, whatever they may be.)
                    (_, (None, Some(most))) => Some(LPA::Lp(most)),
                    (v, _) => v,
                }
            )
        }
        "max-height" | "max-block-size" => {
            // (Its content is what a box is as high as anyway.)
            let none = |k: &str| matches!(k, "none" | "stretch") || k.ends_with("-content") || k == "-webkit-fill-available";
            set!(s.max_height, if keyword(v).is_some_and(|k| none(&k)) { Some(None) } else { lp(v).map(Some) })
        }
        "overflow-x" => set!(s.overflow_x, kw_enum(v, Overflow::parse)),
        "overflow-y" => set!(s.overflow_y, kw_enum(v, Overflow::parse)),
        "opacity" => set!(
            s.opacity,
            match values::single(v) {
                Some(CV::Token(Token::Percentage(p))) => Some(p / 100.0),
                _ => values::number(v),
            }
            .map(|o| o.clamp(0.0, 1.0))
        ),
        "visibility" => set!(s.visibility, kw_enum(v, Visibility::parse)),
        "pointer-events" => {
            set!(s.pointer_events, kw_enum(v, PointerEvents::parse).or_else(|| v.first().and_then(CV::ident).map(|_| PointerEvents::Auto)))
        }
        "user-select" | "-webkit-user-select" => set!(s.user_select, kw_enum(v, UserSelect::parse)),
        "scroll-behavior" => set!(
            s.scroll_smooth,
            match keyword(v).as_deref() {
                Some("smooth") => Some(true),
                Some("auto") => Some(false),
                _ => None,
            }
        ),
        // Set by the browser's own sheet only (`[inert]`), and for good.
        "-oxide-inert" => {
            s.inert = true;
            true
        }
        n if svg::is_property(n) => {
            if n == "fill" {
                let fill = if keyword(v).as_deref() == Some("none") { Some(Fill::None) } else { values::color(v).map(Fill::Color) };
                s.fill = fill.unwrap_or(s.fill);
            }
            let mut new = s.svg.clone();
            let known = svg::declare(&mut new, n, v, ctx);
            put!(s.svg, new);
            known
        }
        "color" => set!(
            s.color,
            values::color(v).map(|c| match c {
                ColorValue::Rgba(c) => c,
                ColorValue::CurrentColor => parent.color,
            })
        ),
        "background-color" => set!(s.background_color, values::color(v)),
        "background-image" => set!(s.background_image, crate::paint::image_sources(v, ctx)),
        "background-size" => set!(s.background_size, Layers::parse(v, |v| bg_size(v, ctx))),
        "background-position" => set!(s.background_position, Layers::parse(v, |v| bg_position(v, ctx))),
        "background-position-x" | "background-position-y" => {
            let x = name.ends_with('x');
            let one = |v: &[CV]| {
                let parts: Vec<&CV> = significant(v).collect();
                let wrong =
                    |c: &&CV| c.ident().is_some_and(|i| matches!(i.to_ascii_lowercase().as_str(), "left" | "right") != x && i != "center");
                (!parts.iter().any(wrong)).then_some(())?;
                // (A length alone is one across.)
                let words = parts.iter().any(|c| c.ident().is_some());
                crate::paint::position(&parts, ctx).map(|p| if x || !words { (p.0, p.0) } else { (p.1, p.1) })
            };
            match Layers::parse(v, one) {
                Some(p) => {
                    put!(s.background_position, one_axis(&s.background_position, &p, x));
                    true
                }
                None => false,
            }
        }
        "background-repeat" => set!(s.background_repeat, Layers::parse(v, bg_repeat)),
        "background-origin" => set!(s.background_origin, Layers::parse(v, |v| kw_enum(v, BgBox::parse).filter(|b| *b != BgBox::Text))),
        "background-clip" => set!(s.background_clip, Layers::parse(v, |v| kw_enum(v, BgBox::parse))),
        "background-attachment" => set!(s.background_attachment, Layers::parse(v, |v| kw_enum(v, BgAttachment::parse))),
        "object-fit" => set!(s.object_fit, kw_enum(v, ObjectFit::parse)),
        "object-position" => set!(s.object_position, crate::paint::position(&significant(v).collect::<Vec<_>>(), ctx)),
        "aspect-ratio" => set!(s.aspect_ratio, AspectRatio::parse(v)),
        // (What it does is in `cascade_one`: other values depend on it.)
        "color-scheme" => set!(s.color_scheme, ColorScheme::parse(v)),
        // (Seen to before all others.)
        "zoom" => zoom(v).is_some(),
        "mask-image" => set!(s.mask_image, crate::paint::image_source(v, ctx)),
        "box-shadow" => set!(s.box_shadow, crate::paint::box_shadow(v, ctx).map(Usual::new)),
        "transform" => set!(s.transform, crate::transform::transform(v, ctx)),
        "translate" => set!(s.translate, crate::transform::translate(v, ctx)),
        "rotate" => set!(s.rotate, crate::transform::rotate(v, ctx)),
        "scale" => set!(s.scale, crate::transform::scale(v, ctx)),
        "text-shadow" => set_look!(s.text_look.shadows, look::text_shadow(v, ctx)),
        "-webkit-text-fill-color" => set_look!(s.text_look.fill, values::color(v).map(Some)),
        "text-underline-offset" => set_look!(s.text_look.underline_offset, or_auto(v, lp)),
        "accent-color" => set_look!(s.text_look.accent, or_auto(v, values::color)),
        "caret-color" => set_look!(s.text_look.caret, or_auto(v, values::color)),
        "font-feature-settings" => set_look!(s.letters.settings, features::settings(v)),
        "font-kerning" => set_look!(s.letters.kerning, features::parse(name, v)),
        "font-variant-caps" => set_look!(s.letters.caps, features::parse(name, v)),
        "font-variant-ligatures" => set_look!(s.letters.ligatures, features::parse(name, v)),
        "font-variant-numeric" => set_look!(s.letters.numeric, features::parse(name, v)),
        "font-variant-position" => set_look!(s.letters.position, features::parse(name, v)),
        "text-decoration-style" => set_look!(s.look.line_style, kw_enum(v, look::LineStyle::parse)),
        "text-decoration-thickness" => {
            set_look!(s.look.line_width, if keyword(v).as_deref() == Some("from-font") { Some(None) } else { or_auto(v, lp) })
        }
        "clip-path" => set_look!(s.look.clip_path, look::clip_path(v, ctx)),
        "clip" => set_look!(s.look.clip, look::clip(v, ctx)),
        "filter" => set_look!(s.look.filter, look::filter(v, ctx)),
        "backdrop-filter" => set_look!(s.look.backdrop_filter, look::filter(v, ctx)),
        "mix-blend-mode" => set_look!(s.look.blend, kw_enum(v, look::Blend::parse)),
        "isolation" => set_look!(
            s.look.isolated,
            match keyword(v).as_deref() {
                Some("isolate") => Some(true),
                Some("auto") => Some(false),
                _ => None,
            }
        ),
        "scrollbar-width" => set_look!(s.look.scrollbar, kw_enum(v, look::Scrollbar::parse)),
        "backface-visibility" => set_look!(
            s.look.backface_hidden,
            match keyword(v).as_deref() {
                Some("hidden") => Some(true),
                Some("visible") => Some(false),
                _ => None,
            }
        ),
        "transform-style" => set_look!(
            s.look.keeps_space,
            match keyword(v).as_deref() {
                Some("preserve-3d") => Some(true),
                Some("flat") => Some(false),
                _ => None,
            }
        ),
        "appearance" => set!(s.appearance, keyword(v).map(|k| k != "none")),
        "transform-origin" => set!(s.transform_origin, crate::paint::transform_origin(v, ctx)),
        "mask-size" => set!(s.mask_size, bg_size(v, ctx)),
        "mask-position" => set!(s.mask_position, bg_position(v, ctx)),
        "mask-repeat" => set!(s.mask_repeat, bg_repeat(v)),
        "font-family" => set!(s.font_family, font_family(v).map(Arc::new)),
        "font-size" => {
            let around = parent.font_size * (s.zoom / parent.zoom);
            let size = match keyword(v).as_deref() {
                Some("smaller") => Some(around / 1.2),
                Some("larger") => Some(around * 1.2),
                Some(k) => FONT_SIZE_KEYWORDS.iter().find(|(n, _)| *n == k).map(|(_, px)| *px * s.zoom),
                None => {
                    // em and % refer to the parent's font size here.
                    let pctx = LengthContext { font_size: around, ..*ctx };
                    values::length_percentage(v, &pctx).map(|l| l.resolve(around))
                }
            };
            // (Sizes with a name are others for `monospace`, and so is what goes by them.)
            let absolute = match values::single(v) {
                Some(CV::Token(Token::Ident(k))) if k.ends_with("er") => parent.font_absolute,
                Some(CV::Token(Token::Ident(_))) => false,
                Some(c) => parent.font_absolute || !goes_by_font(c),
                None => false,
            };
            if size.is_some_and(|s| s >= 0.0) {
                s.font_absolute = absolute;
            }
            set!(s.font_size, size.filter(|s| *s >= 0.0).map(|s| s.min(MAX_FONT_SIZE)))
        }
        "font-weight" => set!(s.font_weight, font_weight(v, parent.font_weight)),
        "font-style" => set!(
            s.font_style,
            values::significant(v).next().and_then(|c| c.ident()).and_then(|k| FontStyle::parse(&k.to_ascii_lowercase()))
        ),
        "line-height" => set!(
            s.line_height,
            match values::single(v) {
                Some(c) if c.ident().is_some_and(|i| i.eq_ignore_ascii_case("normal")) => Some(LineHeight::Normal),
                _ => match values::number(v) {
                    Some(n) => (n >= 0.0).then_some(LineHeight::Number(n.min(MAX_FONT_SIZE))),
                    None => lp(v).map(|l| LineHeight::Px(l.resolve(s.font_size))),
                },
            }
        ),
        "text-align" => set!(s.text_align, kw_enum(v, TextAlign::parse)),
        "text-decoration-line" => {
            let mut bits = 0u8;
            for c in significant(v) {
                match c.ident().map(str::to_ascii_lowercase).as_deref() {
                    Some("none") => {}
                    Some("underline") => bits |= DECORATION_UNDERLINE,
                    Some("overline") => bits |= DECORATION_OVERLINE,
                    Some("line-through") => bits |= DECORATION_LINE_THROUGH,
                    _ => return false,
                }
            }
            s.text_decoration_line = bits;
            true
        }
        "text-decoration-color" => set!(s.text_decoration_color, values::color(v)),
        "text-transform" => set!(s.text_transform, kw_enum(v, TextTransform::parse)),
        "text-indent" => set!(s.text_indent, lp(v)),
        "overflow-wrap" | "word-wrap" => {
            let word = keyword(v);
            if matches!(word.as_deref(), Some("normal" | "break-word" | "anywhere")) {
                s.wrap_anywhere = word.as_deref() == Some("anywhere");
            }
            set!(
                s.overflow_wrap,
                match word.as_deref() {
                    Some("normal") => Some(false),
                    Some("break-word" | "anywhere") => Some(true),
                    _ => None,
                }
            )
        }
        // (`white-space` sets the mode as well: whichever comes last counts.)
        "text-wrap" | "text-wrap-mode" | "text-wrap-style" => {
            let words: Vec<_> = v.iter().filter_map(|c| c.ident()).map(str::to_ascii_lowercase).collect();
            let mode = |w: &str| name != "text-wrap-style" && matches!(w, "wrap" | "nowrap");
            let style = |w: &str| name != "text-wrap-mode" && matches!(w, "auto" | "balance" | "pretty" | "stable");
            if words.is_empty() || !words.iter().all(|w| mode(w) || style(w)) {
                return false;
            }
            for c in words {
                match (c.as_str(), s.white_space) {
                    ("nowrap", WhiteSpace::Normal | WhiteSpace::PreLine) => s.white_space = WhiteSpace::Nowrap,
                    ("nowrap", WhiteSpace::PreWrap | WhiteSpace::BreakSpaces) => s.white_space = WhiteSpace::Pre,
                    ("wrap", WhiteSpace::Nowrap) => s.white_space = WhiteSpace::Normal,
                    ("wrap", WhiteSpace::Pre) => s.white_space = WhiteSpace::PreWrap,
                    _ => {}
                }
                if name != "text-wrap-mode" {
                    s.text_balance = c == "balance";
                }
            }
            true
        }
        "word-break" => set!(
            s.word_break_all,
            match keyword(v).as_deref() {
                Some("normal" | "keep-all" | "auto-phrase") => Some(false),
                Some("break-all") => Some(true),
                // Deprecated: behaves like `overflow-wrap: anywhere`.
                Some("break-word") => {
                    (s.overflow_wrap, s.wrap_anywhere) = (true, true);
                    Some(false)
                }
                _ => None,
            }
        ),
        "white-space" | "white-space-collapse" => set!(
            s.white_space,
            kw_enum(v, |k| WhiteSpace::parse(match k {
                "preserve" => "pre-wrap",
                "collapse" => "normal",
                k => k,
            }))
        ),
        "letter-spacing" => set!(
            s.letter_spacing,
            if keyword(v).as_deref() == Some("normal") { Some(0.0) } else { values::single(v).and_then(|c| values::length_px(c, ctx)) }
        ),
        "word-spacing" => set!(
            s.word_spacing,
            if keyword(v).as_deref() == Some("normal") { Some(0.0) } else { values::single(v).and_then(|c| values::length_px(c, ctx)) }
        ),
        "vertical-align" => set!(s.vertical_align, kw_enum(v, VerticalAlign::parse).or_else(|| lp(v).map(VerticalAlign::Raised))),
        "column-rule-width" => set!(s.column_rule_width, border_width(v, ctx)),
        "column-rule-style" => set!(s.column_rule_style, kw_enum(v, BorderStyle::parse)),
        "column-rule-color" => set!(s.column_rule_color, values::color(v)),
        "column-count" => set!(
            s.column_count,
            if keyword(v).as_deref() == Some("auto") {
                Some(None)
            } else {
                values::number(v).filter(|n| *n >= 1.0 && n.fract() == 0.0).map(|n| Some(n as u32))
            }
        ),
        "column-width" => set!(
            s.column_width,
            if keyword(v).as_deref() == Some("auto") {
                Some(None)
            } else {
                values::single(v).and_then(|c| values::length_px(c, ctx)).filter(|w| *w >= 0.0).map(Some)
            }
        ),
        "column-fill" => set!(
            s.column_fill_auto,
            match keyword(v).as_deref() {
                Some("auto") => Some(true),
                Some("balance" | "balance-all") => Some(false),
                _ => None,
            }
        ),
        "column-span" => set!(
            s.column_span_all,
            match keyword(v).as_deref() {
                Some("all") => Some(true),
                Some("none") => Some(false),
                _ => None,
            }
        ),
        "break-inside" => set!(
            s.break_inside_avoid,
            match keyword(v).as_deref() {
                Some("avoid" | "avoid-column") => Some(true),
                Some("auto" | "avoid-page" | "avoid-region") => Some(false),
                _ => None,
            }
        ),
        "outline-width" => set!(s.outline_width, border_width(v, ctx)),
        // `auto` is the UA's focus ring style: drawn solid.
        "outline-style" => {
            set!(s.outline_style, kw_enum(v, |k| if k == "auto" { Some(BorderStyle::Solid) } else { BorderStyle::parse(k) }))
        }
        "outline-color" => {
            set!(s.outline_color, if keyword(v).as_deref() == Some("invert") { Some(ColorValue::CurrentColor) } else { values::color(v) })
        }
        "outline-offset" => set!(s.outline_offset, values::single(v).and_then(|c| values::length_px(c, ctx))),
        // `cursor: url(x.cur), pointer`: the keyword fallback is what we can show.
        "cursor" => set!(
            s.cursor,
            significant(v)
                .filter_map(|c| c.ident())
                .last()
                .and_then(|k| Cursor::parse(k.to_ascii_lowercase().trim_start_matches("-webkit-")))
        ),
        "list-style-type" => set!(s.list_style_type, values::single(v).and_then(ListStyleType::parse)),
        "counter-reset" => set!(s.counter_reset, crate::counters::changes(v, 0)),
        "counter-increment" => set!(s.counter_increment, crate::counters::changes(v, 1)),
        "counter-set" => set!(s.counter_set, crate::counters::changes(v, 0)),
        "list-style-position" => set!(s.list_style_position, kw_enum(v, ListStylePosition::parse)),
        "border-collapse" => set!(
            s.border_collapse,
            match keyword(v).as_deref() {
                Some("collapse") => Some(true),
                Some("separate") => Some(false),
                _ => None,
            }
        ),
        "caption-side" => set!(
            s.caption_bottom,
            match keyword(v).as_deref() {
                Some("bottom") => Some(true),
                Some("top") => Some(false),
                _ => None,
            }
        ),
        "table-layout" => set!(
            s.table_layout_fixed,
            match keyword(v).as_deref() {
                Some("fixed") => Some(true),
                Some("auto") => Some(false),
                _ => None,
            }
        ),
        "border-spacing" => set!(s.border_spacing, significant(v).next().and_then(|c| values::length_px(c, ctx)).filter(|w| *w >= 0.0)),
        "flex-direction" => set!(s.flex_direction, kw_enum(v, FlexDirection::parse)),
        "flex-wrap" => set!(s.flex_wrap, kw_enum(v, FlexWrap::parse)),
        "flex-grow" => set!(s.flex_grow, values::number(v).filter(|n| *n >= 0.0)),
        "flex-shrink" => set!(s.flex_shrink, values::number(v).filter(|n| *n >= 0.0)),
        "flex-basis" => {
            put!(s.in_ch[3], in_ch(v, ctx));
            set!(
                s.flex_basis,
                match keyword(v).as_deref() {
                    Some("content") => Some(LPA::Auto),
                    _ if matches!(v, [CV::Token(Token::Percentage(0.0))]) => Some(LPA::Lp(NO_SHARE)),
                    _ => sizing(v, ctx),
                }
            )
        }
        "order" => set!(s.order, values::number(v).map(|n| n as i32)),
        "justify-content" => set!(s.justify_content, alignment(v)),
        "align-items" => set!(s.align_items, alignment(v)),
        "align-self" => set!(s.align_self, alignment(v)),
        "align-content" => set!(s.align_content, alignment(v)),
        "justify-items" => set!(s.justify_items, alignment(v)),
        "justify-self" => set!(s.justify_self, alignment(v)),
        "grid-template-columns" => set!(s.grid_template_columns, crate::grid::track_list(v, ctx).map(Usual::new)),
        "grid-template-rows" => set!(s.grid_template_rows, crate::grid::track_list(v, ctx).map(Usual::new)),
        "grid-template-areas" => set!(s.grid_template_areas, crate::grid::template_areas(v)),
        "grid-auto-columns" => set!(s.grid_auto_columns, crate::grid::auto_tracks(v, ctx).map(Usual::new)),
        "grid-auto-rows" => set!(s.grid_auto_rows, crate::grid::auto_tracks(v, ctx).map(Usual::new)),
        "grid-auto-flow" => set!(s.grid_auto_flow, crate::grid::Flow::parse(v)),
        "grid-row-start" => set!(s.grid_row_start, crate::grid::grid_line(&significant(v).collect::<Vec<_>>())),
        "grid-row-end" => set!(s.grid_row_end, crate::grid::grid_line(&significant(v).collect::<Vec<_>>())),
        "grid-column-start" => set!(s.grid_column_start, crate::grid::grid_line(&significant(v).collect::<Vec<_>>())),
        "grid-column-end" => set!(s.grid_column_end, crate::grid::grid_line(&significant(v).collect::<Vec<_>>())),
        "row-gap" => set!(s.row_gap, if keyword(v).as_deref() == Some("normal") { Some(None) } else { lp(v).map(Some) }),
        "column-gap" => set!(s.column_gap, if keyword(v).as_deref() == Some("normal") { Some(None) } else { lp(v).map(Some) }),
        "content" => {
            use crate::counters::Part;
            let mut text = String::new();
            let mut parts = Vec::new();
            let mut any = false;
            let next = |text: &mut String, parts: &mut Vec<Part>| {
                if !text.is_empty() {
                    parts.push(Part::Text(std::mem::take(text).into()));
                }
            };
            for c in significant(v) {
                match c {
                    CV::Token(Token::String(s)) => {
                        text.push_str(s);
                        any = true;
                    }
                    CV::Token(Token::Ident(k)) => match k.to_ascii_lowercase().as_str() {
                        "none" | "normal" => {
                            put!(s.content, None);
                            return true;
                        }
                        "open-quote" => {
                            text.push('\u{201C}');
                            any = true;
                        }
                        "close-quote" => {
                            text.push('\u{201D}');
                            any = true;
                        }
                        _ => any = true,
                    },
                    CV::Function { name, args } if name.eq_ignore_ascii_case("counter") || name.eq_ignore_ascii_case("counters") => {
                        let Some(c) = crate::counters::counter(name, args) else { return false };
                        next(&mut text, &mut parts);
                        parts.push(c);
                        any = true;
                    }
                    // What comes after it is said instead of it.
                    CV::Token(Token::Delim('/')) => break,
                    c if crate::paint::image_source(std::slice::from_ref(c), ctx).flatten().is_some_and(|i| i.url().is_some()) => {
                        next(&mut text, &mut parts);
                        let image = crate::paint::image_source(std::slice::from_ref(c), ctx).flatten();
                        parts.extend(image.and_then(|i| i.url().cloned()).map(Part::Image));
                        any = true;
                    }
                    // Valid, but nothing Oxide shows (gradients).
                    _ => any = true,
                }
            }
            if any {
                next(&mut text, &mut parts);
                s.content = Some(parts.into());
            }
            any
        }
        n => {
            if let Some(rest) = n.strip_prefix("margin-")
                && let Some(i) = side_index(rest)
            {
                return match lpa(v) {
                    Some(x) => {
                        s.margin.set(i, x);
                        true
                    }
                    None => false,
                };
            }
            if let Some(rest) = n.strip_prefix("padding-")
                && let Some(i) = side_index(rest)
            {
                // (What a sum comes to is known only later.)
                let sum = matches!(values::single(v), Some(CV::Function { .. }));
                return match lp(v).filter(|l| l.px >= 0.0 && l.percent >= 0.0 || sum && (l.px > 0.0 || l.percent > 0.0)) {
                    Some(x) => {
                        s.padding.set(i, x);
                        true
                    }
                    None => false,
                };
            }
            if let Some(rest) = n.strip_prefix("border-") {
                let mut parts = rest.splitn(2, '-');
                let side = parts.next().unwrap_or("");
                let prop = parts.next().unwrap_or("");
                if let Some(i) = side_index(side)
                    && !rest.ends_with("-radius")
                {
                    return match prop {
                        "width" => border_width(v, ctx).map(|w| s.border_width.set(i, w)).is_some(),
                        "style" => kw_enum(v, BorderStyle::parse).map(|b| s.border_style.set(i, b)).is_some(),
                        "color" => values::color(v).map(|c| s.border_color.set(i, c)).is_some(),
                        _ => false,
                    };
                }
                if let Some((corner, _)) = rest.split_once("-radius") {
                    let idx = match corner {
                        "top-left" => 0,
                        "top-right" => 1,
                        "bottom-right" => 2,
                        "bottom-left" => 3,
                        _ => return false,
                    };
                    let first = significant(v).next().cloned();
                    return match first.and_then(|c| values::lp_from(&c, ctx)) {
                        Some(r) => {
                            s.border_radius[idx] = r;
                            true
                        }
                        None => false,
                    };
                }
            }
            false // unknown property
        }
    }
}

fn goes_by_font(c: &CV) -> bool {
    match c {
        CV::Token(Token::Percentage(_)) => true,
        CV::Token(Token::Dimension(_, u)) => {
            matches!(u.to_ascii_lowercase().as_str(), "em" | "rem" | "ex" | "ch" | "cap" | "ic" | "lh" | "rlh")
        }
        CV::Function { args: v, .. } | CV::Block { contents: v, .. } => v.iter().any(goes_by_font),
        _ => false,
    }
}

/// A width, and the least and the most it is. Of `min(100%, 1200px)` nobody knows the
/// smaller one before layout: that is a width of `100%`, but `1200px` at the most.
fn limited(v: &[CV], ctx: &LengthContext) -> (Option<LPA>, (Option<LP>, Option<LP>)) {
    let all = |v: Option<LPA>| (v, (None, None));
    let Some(CV::Function { name, args }) = values::single(v) else { return all(sizing(v, ctx)) };
    let parts = || {
        args.split(|c| matches!(c, CV::Token(Token::Comma))).map(|p| {
            values::length_percentage(p, ctx).or_else(|| {
                // (`100% - 2rem` needs no `calc()` in there.)
                values::lp_from(&CV::Function { name: "calc".into(), args: p.to_vec() }, ctx)
            })
        })
    };
    let Some(parts) = parts().collect::<Option<Vec<LP>>>() else { return all(sizing(v, ctx)) };
    let goes = |l: &LP| l.percent != 0.0;
    match (name.to_ascii_lowercase().as_str(), &parts[..]) {
        ("min", [a, b]) if goes(a) != goes(b) => {
            let (own, most) = if goes(a) { (a, b) } else { (b, a) };
            (Some(LPA::Lp(*own)), (None, Some(*most)))
        }
        ("max", [a, b]) if goes(a) != goes(b) => {
            let (own, least) = if goes(a) { (a, b) } else { (b, a) };
            (Some(LPA::Lp(*own)), (Some(*least), None))
        }
        ("clamp", [least, own, most]) if parts.iter().any(goes) => (Some(LPA::Lp(*own)), (Some(*least), Some(*most))),
        _ => all(sizing(v, ctx)),
    }
}

fn sizing(v: &[CV], ctx: &LengthContext) -> Option<LPA> {
    match keyword(v).as_deref() {
        Some("auto") => Some(LPA::Auto),
        Some("-webkit-fill-available" | "stretch") => Some(LPA::Content(ContentSize::Fill)),
        Some("min-content" | "-webkit-min-content") => Some(LPA::Content(ContentSize::Min)),
        Some("max-content" | "-webkit-max-content") => Some(LPA::Content(ContentSize::Max)),
        Some("fit-content" | "-webkit-fit-content" | "-moz-fit-content") => Some(LPA::Content(ContentSize::Fit)),
        _ => values::length_percentage(v, ctx).filter(|l| l.px >= 0.0 || l.percent != 0.0).map(LPA::Lp),
    }
}

/// `min-height`: the content sizes behave like `auto` there.
fn min_sizing(v: &[CV], ctx: &LengthContext) -> Option<LPA> {
    sizing(v, ctx).map(|l| if matches!(l, LPA::Content(_)) { LPA::Auto } else { l })
}

fn alignment(v: &[CV]) -> Option<Alignment> {
    // Ignore `safe`/`unsafe`/`first`/`last` prefixes.
    let kws: Vec<String> = significant(v).filter_map(|c| c.ident().map(str::to_ascii_lowercase)).collect();
    kws.iter().rev().find_map(|k| Alignment::parse(k))
}

// ---------------------------------------------------------------------------------------
// var()

/// Why `var()` gave no value.
enum NoValue {
    /// A property that isn't set, without a fallback.
    Missing,
    /// It leads back to `path[_]`: those properties, from there on, have no value.
    Cycle(usize),
    /// It would be too big, or nested too deep.
    TooMuch,
}

/// Component values one `var()` substitution may give.
const MAX_SUBSTITUTED: usize = 16 << 10;
/// And all the custom properties of a document together, beyond [`FREE`]. `--a: var(--b)
/// var(--b)` doubles from element to element or from property to property.
const MAX_CUSTOM: usize = 4 << 20;
/// What a declaration may add to its own size for nothing: design systems set hundreds of
/// small properties on every button.
const FREE: usize = 16;

/// `work`: how many component values there is time for, less those it reads.
fn substitute(v: &[CV], custom: &CustomProperties, work: &mut usize) -> Option<Vec<CV>> {
    let left = MAX_SUBSTITUTED.min(*work);
    let mut sub = Substitution { custom, path: Vec::new(), left, depth: 0 };
    let out = sub.run(v).ok();
    *work -= left - sub.left;
    out
}

/// `v` with the values of these properties for each `var()`.
pub(crate) fn substituted(v: &[CV], custom: &CustomProperties) -> Option<Vec<CV>> {
    if has_var(v) { substitute(v, custom, &mut MAX_SUBSTITUTED.clone()) } else { Some(v.to_vec()) }
}

/// How many component values there are in `v`.
pub(crate) fn weight(v: &[CV]) -> usize {
    let of = |c: &CV| match c {
        CV::Function { args: v, .. } | CV::Block { contents: v, .. } => 1 + weight(v),
        _ => 1,
    };
    v.iter().map(of).sum()
}

struct Substitution<'c> {
    custom: &'c CustomProperties,
    /// The custom properties whose values are being substituted.
    path: Vec<&'c str>,
    /// How many component values it may still make.
    left: usize,
    /// Blocks, functions and `var()`s it is in: as many as the parser allows, so results
    /// are no deeper than what is written out.
    depth: usize,
}

impl<'c> Substitution<'c> {
    fn run(&mut self, v: &'c [CV]) -> Result<Vec<CV>, NoValue> {
        if self.depth >= crate::parser::MAX_NESTING {
            return Err(NoValue::TooMuch);
        }
        self.depth += 1;
        let r = self.values(v);
        self.depth -= 1;
        r
    }

    fn values(&mut self, v: &'c [CV]) -> Result<Vec<CV>, NoValue> {
        let mut out = Vec::new();
        for c in v {
            self.left = self.left.checked_sub(1).ok_or(NoValue::TooMuch)?;
            match c {
                CV::Function { name, args } if name == "var" => {
                    let mut parts = args.splitn(2, |a| matches!(a, CV::Token(Token::Comma)));
                    let first = parts.next().and_then(|p| significant(p).next());
                    let var_name = first.and_then(|c| c.ident()).ok_or(NoValue::Missing)?;
                    let fallback = parts.next();
                    if let Some(i) = self.path.iter().position(|p| *p == var_name) {
                        return Err(NoValue::Cycle(i));
                    }
                    let value = match self.custom.get(var_name) {
                        // Absurd nesting has no value.
                        Some(val) if self.path.len() < 16 => {
                            self.path.push(var_name);
                            let r = self.run(val);
                            self.path.pop();
                            r
                        }
                        _ => Err(NoValue::Missing),
                    };
                    match value {
                        Ok(v) => out.extend(v),
                        Err(NoValue::Cycle(i)) if i < self.path.len() => return Err(NoValue::Cycle(i)),
                        Err(NoValue::TooMuch) => return Err(NoValue::TooMuch),
                        Err(_) => out.extend(self.run(fallback.ok_or(NoValue::Missing)?)?),
                    }
                }
                // Nothing of a screen here is hidden behind a notch.
                CV::Function { name, args } if name.eq_ignore_ascii_case("env") => {
                    let mut parts = args.splitn(2, |a| matches!(a, CV::Token(Token::Comma)));
                    let known = parts.next().and_then(|p| significant(p).next()).and_then(|c| c.ident());
                    match (known.is_some_and(|n| n.starts_with("safe-area-")), parts.next()) {
                        (true, _) => out.push(CV::Token(Token::Dimension(0.0, "px".into()))),
                        (_, fallback) => out.extend(self.run(fallback.ok_or(NoValue::Missing)?)?),
                    }
                }
                CV::Function { name, args } => out.push(CV::Function { name: name.clone(), args: self.run(args)? }),
                CV::Block { open, contents } => out.push(CV::Block { open: *open, contents: self.run(contents)? }),
                t => out.push(t.clone()),
            }
        }
        Ok(out)
    }
}

fn take(room: &AtomicUsize, used: usize) {
    let mut left = room.load(Relaxed);
    while let Err(now) = room.compare_exchange_weak(left, left.saturating_sub(used), Relaxed, Relaxed) {
        left = now;
    }
}

fn has_var(v: &[CV]) -> bool {
    v.iter().any(|c| match c {
        CV::Function { name, args } => name == "var" || name == "env" || has_var(args),
        CV::Block { contents, .. } => has_var(contents),
        _ => false,
    })
}

// ---------------------------------------------------------------------------------------
// Rule index and cascade

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Origin {
    UserAgent,
    Author,
    /// An author rule from a shadow tree, applied to its host (`:host`) or to a
    /// slotted element (`::slotted`).
    Shadow,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct StyleContext {
    /// Hover/active/focus state used for dynamic pseudo-classes.
    pub state: crate::selector::ElementState,
    pub media: crate::media::MediaContext,
}

#[derive(Clone, Copy)]
struct IndexedRule<'a> {
    selector: &'a Selector,
    block: &'a Block,
    within: Option<&'a Within>,
    owner: Option<NodeId>,
    origin: Origin,
    /// Of [`Origin::Shadow`]: how far out its tree is. Those of the outer ones win.
    outer: u8,
    /// Later layers win; what is in none comes after them all.
    layer: u32,
    /// How near the root of its `@scope` is, for one that matched: more is nearer.
    near: u32,
    order: u32,
}

/// The cascade layers of a tree, in the order they are first named.
#[derive(Default)]
struct LayerOrder {
    /// By name: each with the layers in it.
    inside: Vec<Vec<(Arc<str>, u32)>>,
    /// The sheets that were added, by their rules, and which time it is for this one: its
    /// layers without a name are others each time.
    sheets: Vec<usize>,
    time: usize,
}

impl LayerOrder {
    /// What isn't in a layer, for [`IndexedRule::layer`].
    const NONE: u32 = u32::MAX;

    /// The number of `name` in the layer `at` (0: in none).
    fn find(&mut self, at: u32, name: &[Arc<str>]) -> u32 {
        if self.inside.is_empty() {
            self.inside.push(Vec::new());
        }
        let time = self.time;
        let again = |n: &Arc<str>| if time > 0 && n.starts_with('\u{1}') { format!("{n}+{time}").into() } else { n.clone() };
        name.iter().map(again).fold(at, |at, n| {
            if let Some((_, i)) = self.inside[at as usize].iter().find(|(x, _)| *x == n) {
                return *i;
            }
            let i = self.inside.len() as u32;
            self.inside.push(Vec::new());
            self.inside[at as usize].push((n, i));
            i
        })
    }

    /// The place of each layer: after those in it, which come before what is only in it.
    fn places(&self) -> Vec<u32> {
        if self.inside.is_empty() {
            return Vec::new();
        }
        let mut places = vec![Self::NONE; self.inside.len()];
        let mut next = 1;
        // (Which layers are left to do, and whether those in them are done.)
        let mut left: Vec<(u32, bool)> = vec![(0, false)];
        while let Some((at, done)) = left.pop() {
            if done {
                places[at as usize] = next;
                next += 1;
                continue;
            }
            if at != 0 {
                left.push((at, true));
            }
            left.extend(self.inside[at as usize].iter().rev().map(|(_, i)| (*i, false)));
        }
        places
    }
}

#[derive(Default)]
struct RuleIndex<'a> {
    by_id: HashMap<Atom, Vec<IndexedRule<'a>>>,
    by_class: HashMap<Atom, Vec<IndexedRule<'a>>>,
    by_tag: HashMap<Atom, Vec<IndexedRule<'a>>>,
    universal: Vec<IndexedRule<'a>>,
    count: usize,
    /// Which rules this index holds: element rules, or one pseudo-element's.
    pseudo: Option<PseudoElement>,
}

/// Puts the rules of a tree's sheets into indexes, each into the one it is for. (All in one
/// go: a page can have ten thousand of them.)
struct Indexing<'i, 'a> {
    indexes: &'i mut [RuleIndex<'a>],
    ctx: &'i StyleContext,
    layers: LayerOrder,
    order: u32,
}

/// Where the rules being added to an index come from.
#[derive(Clone, Copy)]
struct Added {
    origin: Origin,
    owner: Option<NodeId>,
    /// Of [`LayerOrder`].
    layer: u32,
}

impl<'i, 'a> Indexing<'i, 'a> {
    fn new(indexes: &'i mut [RuleIndex<'a>], ctx: &'i StyleContext) -> Self {
        Self { indexes, ctx, layers: LayerOrder::default(), order: 0 }
    }

    fn add_sheet(&mut self, sheet: &'a Stylesheet, origin: Origin) {
        if sheet.has_unnamed_layers() {
            let rules = sheet.rules.as_ptr() as usize;
            self.layers.time = self.layers.sheets.iter().filter(|r| **r == rules).count();
            self.layers.sheets.push(rules);
        }
        let layer = if sheet.layer.is_empty() { 0 } else { self.layers.find(0, &sheet.layer) };
        self.add_rules(&sheet.rules, Added { origin, owner: sheet.owner, layer });
        self.layers.time = 0;
    }

    /// Gives each rule the place of its layer, once all are known.
    fn order_layers(self) {
        let places = self.layers.places();
        for i in self.indexes {
            let named = [&mut i.by_id, &mut i.by_class, &mut i.by_tag].into_iter().flat_map(HashMap::values_mut);
            for r in named.chain([&mut i.universal]).flatten() {
                r.layer = places.get(r.layer as usize).copied().unwrap_or(LayerOrder::NONE);
            }
        }
    }

    fn add_rules(&mut self, rules: &'a [Rule], from: Added) {
        for r in rules {
            match r {
                Rule::Style(sr) => {
                    self.order += 1;
                    for sel in &sr.selectors {
                        let Some(index) = self.indexes.iter_mut().find(|i| i.pseudo == sel.pseudo_element) else { continue };
                        let ir = IndexedRule {
                            selector: sel,
                            block: &sr.block,
                            within: sr.within.as_deref(),
                            owner: from.owner,
                            origin: from.origin,
                            outer: 0,
                            layer: from.layer,
                            near: 0,
                            order: self.order,
                        };
                        let subj = sel.subject();
                        let bucket = if let Some(id) = &subj.id {
                            index.by_id.entry(id.clone()).or_default()
                        } else if let Some(c) = subj.classes.first() {
                            index.by_class.entry(c.clone()).or_default()
                        } else if let Some(t) = &subj.tag {
                            index.by_tag.entry(t.clone()).or_default()
                        } else {
                            &mut index.universal
                        };
                        bucket.push(ir);
                        index.count += 1;
                    }
                }
                Rule::Media { media, rules } => {
                    if media.matches(&self.ctx.media) {
                        self.add_rules(rules, from);
                    }
                }
                Rule::Layer { name, rules } => {
                    let layer = self.layers.find(from.layer, name);
                    self.add_rules(rules, Added { layer, ..from });
                }
                Rule::Layers(names) => {
                    for n in names {
                        self.layers.find(from.layer, n);
                    }
                }
                Rule::Import { .. } | Rule::FontFace(_) | Rule::Keyframes(..) | Rule::CounterStyle(..) | Rule::Property(..) => {}
            }
        }
    }
}

impl<'a> RuleIndex<'a> {
    fn of(pseudo: Option<PseudoElement>) -> Self {
        Self { pseudo, ..Default::default() }
    }

    /// The rules that match `el`; `around`: what its ancestors are.
    fn candidates(&self, doc: &Document, state: &ElementState, el: NodeId, around: &Ancestors, out: &mut SmallVec<[IndexedRule<'a>; 32]>) {
        let Some(e) = doc.element(el).filter(|_| self.count > 0) else { return };
        let mut push = |list: &Vec<IndexedRule<'a>>| {
            for r in list {
                if !r.selector.could_match(around) {
                    continue;
                }
                match r.within {
                    None if r.selector.matches_originating(doc, state, el) => out.push(*r),
                    None => {}
                    Some(w) => {
                        if let Some(steps) = crate::scope::matches(w, r.owner, r.selector, doc, state, el) {
                            out.push(IndexedRule { near: u32::MAX - steps, ..*r });
                        }
                    }
                }
            }
        };
        if let Some(id) = &e.id
            && let Some(l) = self.by_id.get(id)
        {
            push(l);
        }
        // Each class once: an element can repeat one any number of times.
        let mut seen = std::collections::HashSet::new();
        for (i, c) in e.classes.iter().enumerate() {
            let repeated = if e.classes.len() <= 16 { e.classes[..i].contains(c) } else { !seen.insert(c) };
            if let Some(l) = self.by_class.get(c).filter(|_| !repeated) {
                push(l);
            }
        }
        if let Some(l) = self.by_tag.get(&e.name) {
            push(l);
        }
        push(&self.universal);
        // A selector bucketed under one class can be reached through several of the
        // element's classes only if the element repeats a class; dedupe anyway.
        out.sort_by_key(|r| (r.order, r.selector as *const Selector as usize));
        out.dedup_by_key(|r| (r.order, r.selector as *const Selector as usize));
    }
}

/// Built-in user-agent stylesheet (a compact version of the HTML spec's rendering section).
pub const UA_CSS: &str = r#"
html, address, blockquote, body, center, dialog, div, figure, figcaption, footer, form, header, hr,
legend, listing, main, p, plaintext, pre, search, xmp, article, aside, h1, h2, h3, h4, h5, h6, hgroup,
nav, section, dir, dd, dl, dt, menu, ol, ul, details, summary, fieldset, optgroup, address { display: block; }
head, link, meta, script, style, title, template, noscript, area, base, basefont, datalist, param, rp, [hidden] { display: none; }
slot { display: contents; }
li { display: list-item; }
table { display: table; border-spacing: 2px; border-collapse: separate; box-sizing: border-box; }
caption { display: table-caption; text-align: center; }
thead { display: table-header-group; vertical-align: middle; }
tbody { display: table-row-group; vertical-align: middle; }
tfoot { display: table-footer-group; vertical-align: middle; }
tr { display: table-row; vertical-align: inherit; }
:is(table, thead, tbody, tfoot, tr) > form { display: none !important; }
td, th { display: table-cell; padding: 1px; vertical-align: inherit; }
th { font-weight: bold; text-align: -webkit-center; }
col { display: table-column; }
colgroup { display: table-column-group; }
img, input, button, select, textarea, video, canvas, iframe, embed, object, svg, meter, progress { display: inline-block; }
html { color: canvastext; font-family: serif; line-height: normal; }
body { margin: 8px; }
p, dl, multicol, blockquote, figure, listing, plaintext, pre, xmp { margin-top: 1em; margin-bottom: 1em; }
blockquote, figure { margin-left: 40px; margin-right: 40px; }
dd { margin-left: 40px; }
h1 { font-size: 2em; margin-top: 0.67em; margin-bottom: 0.67em; font-weight: bold; }
h2 { font-size: 1.5em; margin-top: 0.83em; margin-bottom: 0.83em; font-weight: bold; }
h3 { font-size: 1.17em; margin-top: 1em; margin-bottom: 1em; font-weight: bold; }
h4 { margin-top: 1.33em; margin-bottom: 1.33em; font-weight: bold; }
h5 { font-size: 0.83em; margin-top: 1.67em; margin-bottom: 1.67em; font-weight: bold; }
h6 { font-size: 0.67em; margin-top: 2.33em; margin-bottom: 2.33em; font-weight: bold; }
ul, menu, dir, ol { margin-top: 1em; margin-bottom: 1em; padding-left: 40px; }
ol { list-style-type: decimal; }
ul ul, ol ul, ul ol, ol ol { margin-top: 0; margin-bottom: 0; }
ul ul, ol ul { list-style-type: circle; }
ul ul ul, ul ol ul, ol ul ul, ol ol ul { list-style-type: square; }
hr { color: gray; border-style: inset; border-width: 1px; margin: 0.5em auto; }
pre, xmp, plaintext, listing, code, kbd, samp, tt { font-family: monospace; }
pre, xmp, plaintext, listing, textarea { white-space: pre; }
b, strong { font-weight: bolder; }
i, cite, em, var, dfn, address { font-style: italic; }
small { font-size: smaller; }
big { font-size: larger; }
sub { vertical-align: sub; font-size: smaller; }
sup { vertical-align: super; font-size: smaller; }
u, ins { text-decoration: underline; }
s, strike, del { text-decoration: line-through; }
mark { background-color: yellow; color: black; }
a:any-link { color: linktext; text-decoration: underline; }
center { text-align: -webkit-center; }
input[type=hidden i] { display: none; }
nobr { white-space: nowrap; }
fieldset { margin-left: 2px; margin-right: 2px; border: 2px groove gray; padding: 0.35em 0.75em 0.625em; }
legend { padding-left: 2px; padding-right: 2px; }
button, input, select, textarea { color: fieldtext; font-size: 13.333px; font-weight: normal; font-style: normal; font-family: sans-serif; appearance: auto; line-height: normal; letter-spacing: normal; word-spacing: normal; text-transform: none; text-indent: 0; text-shadow: none; text-align: start; }
input, textarea, select { border: 2px inset #767676; padding: 1px 2px; background-color: field; }
textarea { font-family: monospace; }
select { border-width: 1px; padding: 1px 0 1px 4px; box-sizing: border-box; }
input[type=checkbox i], input[type=radio i] { border: none; padding: 0; margin: 3px 3px 3px 4px; background-color: transparent; box-sizing: border-box; }
input[type=range i] { border: none; padding: 0; margin: 2px; background-color: transparent; }
input[type=file i] { border: none; padding: 0; background-color: transparent; }
input[type=color i] { padding: 2px; }
select:-oxide-list { border-width: 2px; padding: 0; box-sizing: content-box; overflow-x: hidden; overflow-y: auto; white-space: nowrap; line-height: 1.2; text-align: start; }
select:-oxide-list option { display: block; padding: 1px 4px; min-height: 1.2em; }
select:-oxide-list optgroup::before { content: attr(label); display: block; padding: 1px 4px; font-weight: bold; }
select:-oxide-list optgroup > option { padding-left: 20px; }
select:-oxide-list option:checked { background-color: #CECECE; color: black; }
select:-oxide-list:focus option:checked { background-color: #D96B43; color: white; }
select:-oxide-list option:disabled { color: graytext; }
select:-oxide-list:focus option:-oxide-current { outline: 1px dotted; outline-offset: -1px; }
button, input[type=button i], input[type=submit i], input[type=reset i] { border: 2px outset buttonborder; padding: 1px 6px; background-color: buttonface; color: buttontext; box-sizing: border-box; text-align: center; }
:is(button, input, select, textarea):disabled { color: graytext; }
input::placeholder, textarea::placeholder { color: #757575; }
img { border-style: none; }
summary { display: list-item; list-style: inside disclosure-closed; }
progress { width: 10em; height: 1em; vertical-align: -0.2em; box-sizing: border-box; }
meter { width: 5em; height: 1em; vertical-align: -0.2em; box-sizing: border-box; }
details[open] > summary { list-style-type: disclosure-open; }
:focus-visible { outline: auto 2px #D96B43; outline-offset: 1px; }
input:focus-visible, textarea:focus-visible, select:focus-visible { outline-offset: 0; }
dialog { position: absolute; left: 0; right: 0; width: fit-content; height: fit-content; margin: auto; border: 3px solid; padding: 1em; background-color: canvas; color: canvastext; }
dialog:not([open]) { display: none; }
[inert] { -oxide-inert: 1; }
[popover] { position: fixed; inset: 0; width: fit-content; height: fit-content; margin: auto; border: 3px solid; padding: 0.25em; overflow: auto; background-color: canvas; color: canvastext; }
[popover]:not(:popover-open):not(dialog[open]) { display: none; }
dialog:popover-open { display: block; }
dialog:modal { position: fixed; overflow: auto; top: 0; bottom: 0; max-width: calc(100% - 6px - 2em); max-height: calc(100% - 6px - 2em); }
::backdrop { display: block; position: fixed; inset: 0; background: rgba(0, 0, 0, 0.1); }
:popover-open::backdrop { pointer-events: none !important; background-color: transparent !important; }
:fullscreen { position: fixed !important; inset: 0 !important; margin: 0 !important; box-sizing: border-box !important; width: 100% !important; height: 100% !important; max-width: none !important; max-height: none !important; z-index: 2147483647 !important; object-fit: contain; transform: none !important; }
video:fullscreen { background: black; }
video { object-fit: contain; }
a:any-link, summary, label[for] { cursor: pointer; }
input, textarea { cursor: text; user-select: text; }
button, select, input[type=submit i], input[type=button i], input[type=reset i], input[type=file i] { user-select: none; }
button, select, input[type=submit i], input[type=button i], input[type=reset i], input[type=checkbox i], input[type=radio i], input[type=image i], input[type=file i], input[type=range i], input[type=color i] { cursor: default; }
:disabled { cursor: default; }
"#;

fn ua_sheet() -> &'static Stylesheet {
    static UA: OnceLock<Stylesheet> = OnceLock::new();
    UA.get_or_init(|| parse_stylesheet(UA_CSS))
}

/// Quirks-mode additions (HTML §15.3.2): documents without a doctype don't let
/// inherited text styles leak into tables.
pub const QUIRKS_CSS: &str = "table { font-weight: initial; font-style: initial; font-size: initial; line-height: initial; white-space: initial; text-align: initial; }";

fn quirks_sheet() -> &'static Stylesheet {
    static Q: OnceLock<Stylesheet> = OnceLock::new();
    Q.get_or_init(|| parse_stylesheet(QUIRKS_CSS))
}

/// The sheets the cascade adds before author sheets (for [`crate::dependence`]).
pub(crate) fn user_agent_sheets() -> [&'static Stylesheet; 2] {
    [ua_sheet(), quirks_sheet()]
}

/// Per-node computed styles plus cascade statistics.
#[derive(Clone)]
pub struct Styles {
    styles: Vec<Option<Arc<ComputedStyle>>>,
    before: HashMap<NodeId, Arc<ComputedStyle>>,
    after: HashMap<NodeId, Arc<ComputedStyle>>,
    backdrop: HashMap<NodeId, Arc<ComputedStyle>>,
    /// The element state these styles were computed with.
    pub state: ElementState,
    pub rules_indexed: usize,
    pub selectors_matched: usize,
    /// What they were computed from, for [`restyle`](restyle::Restyler::restyle).
    media: crate::media::MediaContext,
    sheets: Arc<Vec<Stylesheet>>,
    shadow: Arc<ShadowSheets>,
    /// What is left of [`MAX_CUSTOM`].
    room: usize,
    /// The custom properties of the page before any is set.
    unset: Arc<CustomProperties>,
    /// How large containers are, as far as these styles know ([`crate::container`]).
    pub sizes: Arc<Sizes>,
}

/// The rules of a kind that give something a name. Of two with one name, the one in the
/// stronger layer counts, or else the later one.
fn named<'a, T>(
    sheets: impl Iterator<Item = &'a Stylesheet>,
    media: &crate::media::MediaContext,
    pick: impl Fn(&Rule) -> Option<(String, T)>,
) -> HashMap<String, T> {
    by_strength(sheets, media, pick).into_iter().collect()
}

/// What the `@font-face` rules that apply say, the weakest first.
pub fn font_faces(sheets: &[Stylesheet], media: &crate::media::MediaContext) -> Vec<Vec<crate::Declaration>> {
    by_strength(sheets.iter(), media, |r| match r {
        Rule::FontFace(d) => Some(d.clone()),
        _ => None,
    })
}

/// What `pick` takes of the rules that apply: later ones are stronger, and so are those in a
/// stronger layer.
fn by_strength<'a, T>(
    sheets: impl Iterator<Item = &'a Stylesheet>,
    media: &crate::media::MediaContext,
    pick: impl Fn(&Rule) -> Option<T>,
) -> Vec<T> {
    struct Walk<T> {
        layers: LayerOrder,
        found: Vec<(u32, T)>,
    }
    fn walk<T>(w: &mut Walk<T>, rules: &[Rule], layer: u32, media: &crate::media::MediaContext, pick: &dyn Fn(&Rule) -> Option<T>) {
        for r in rules {
            match r {
                Rule::Layer { name, rules } => {
                    let layer = w.layers.find(layer, name);
                    walk(w, rules, layer, media, pick);
                }
                Rule::Layers(names) => names.iter().for_each(|n| {
                    w.layers.find(layer, n);
                }),
                r => {
                    w.found.extend(pick(r).map(|x| (layer, x)));
                    walk(w, r.inside_for(media), layer, media, pick);
                }
            }
        }
    }
    let mut w = Walk { layers: LayerOrder::default(), found: Vec::new() };
    for s in sheets.filter(|s| s.applies(media)) {
        let layer = if s.layer.is_empty() { 0 } else { w.layers.find(0, &s.layer) };
        walk(&mut w, &s.rules, layer, media, &pick);
    }
    let places = w.layers.places();
    let place = |l: u32| places.get(l as usize).copied().unwrap_or(LayerOrder::NONE);
    w.found.sort_by_key(|(l, _)| place(*l));
    w.found.into_iter().map(|(_, x)| x).collect()
}

impl Styles {
    pub fn get(&self, id: NodeId) -> Option<&ComputedStyle> {
        self.styles.get(id.index()).and_then(|s| s.as_deref())
    }

    pub fn get_arc(&self, id: NodeId) -> Option<&Arc<ComputedStyle>> {
        self.styles.get(id.index()).and_then(|s| s.as_ref())
    }

    /// Those of all elements.
    pub fn all(&self) -> impl Iterator<Item = &ComputedStyle> {
        self.styles.iter().flatten().map(|s| &**s)
    }

    /// The `::before` pseudo-element's style, if it generates content.
    pub fn before(&self, id: NodeId) -> Option<&Arc<ComputedStyle>> {
        self.before.get(&id)
    }

    pub fn after(&self, id: NodeId) -> Option<&Arc<ComputedStyle>> {
        self.after.get(&id)
    }

    /// The style of an open modal dialog's `::backdrop`.
    pub fn backdrop(&self, id: NodeId) -> Option<&Arc<ComputedStyle>> {
        self.backdrop.get(&id)
    }

    /// The sheets it was made with.
    pub fn sheets(&self) -> &[Stylesheet] {
        &self.sheets
    }

    /// The same styles for another viewport: one that no rule or unit tells apart.
    pub fn same_for(&self, media: crate::media::MediaContext) -> Self {
        Self { media, ..self.clone() }
    }

    /// What the styles come from: the same as long as this is.
    pub(crate) fn origin(&self) -> StylesOrigin {
        StylesOrigin(self.sheets.clone(), self.shadow.clone(), self.media)
    }

    /// The `@keyframes` that apply, of the page and of each shadow tree.
    pub(crate) fn keyframes(&self) -> crate::animate::Keyframes {
        let pick = |r: &Rule| if let Rule::Keyframes(name, frames) = r { Some((name.clone(), frames.clone())) } else { None };
        let mut shadow = HashMap::new();
        for (root, l) in self.shadow.iter() {
            let named = named(l.iter().map(|s| &**s), &self.media, pick);
            if !named.is_empty() {
                shadow.insert(*root, named);
            }
        }
        crate::animate::Keyframes { page: named(self.sheets.iter(), &self.media, pick), shadow }
    }

    /// The page's `@counter-style`s.
    pub fn counter_styles(&self) -> crate::counters::CounterStyles {
        let pick = |r: &Rule| if let Rule::CounterStyle(name, style) = r { Some((name.clone(), style.clone())) } else { None };
        crate::counters::CounterStyles(named(self.sheets.iter(), &self.media, pick))
    }

    /// The pseudo-elements there are.
    pub(crate) fn generated(&self) -> impl Iterator<Item = crate::animate::Target> + '_ {
        use crate::animate::{Part, Target};
        let before = self.before.keys().map(|n| Target { node: *n, part: Part::Before });
        before.chain(self.after.keys().map(|n| Target { node: *n, part: Part::After }))
    }

    /// Has the painter move or fade the box of `n`.
    pub fn composite(&mut self, n: NodeId, how: Option<crate::animate::Composited>) {
        if let Some(Some(s)) = self.styles.get_mut(n.index()) {
            Arc::make_mut(s).composited = how;
        }
    }

    pub(crate) fn put(&mut self, t: crate::animate::Target, style: Arc<ComputedStyle>) {
        use crate::animate::Part;
        match t.part {
            Part::Element => {
                if let Some(s) = self.styles.get_mut(t.node.index()) {
                    *s = Some(style);
                }
            }
            Part::Before => drop(self.before.insert(t.node, style)),
            Part::After => drop(self.after.insert(t.node, style)),
        }
    }

    /// `base`, the style of `t`, with what a keyframe declares; and which of the
    /// properties that animate it sets.
    pub(crate) fn with_declarations(
        &self,
        doc: &Document,
        t: crate::animate::Target,
        base: &ComputedStyle,
        decls: &[Declaration],
        work: &mut usize,
    ) -> (ComputedStyle, Vec<crate::animate::Prop>) {
        use crate::animate::{Part, Prop};
        let parent = if t.part == Part::Element { style_parent(doc, t.node).and_then(|p| self.get(p)) } else { self.get(t.node) };
        let initial = ComputedStyle::initial();
        let root_font_size = doc.document_element().and_then(|r| self.get(r)).map_or(16.0, |s| s.rem());
        let units = units_in(&parent.and_then(|p| p.containers.clone()), root_font_size, &self.media);
        let units = LengthContext { zoom: base.zoom, ..units };
        let mut s = base.clone();
        let mut props: Vec<Prop> = Vec::new();
        let set = |name: &str| {
            if let Some(p) = Prop::from_name(name)
                && !props.contains(&p)
            {
                props.push(p);
            }
        };
        let decls = decls.iter().filter(|d| !d.important);
        let mut without = |_: &Declaration, only_layer: bool| only_layer.then(|| Arc::new(base.clone()));
        declare(&mut s, decls, parent.unwrap_or(&initial), (units, &self.media), Some(work), set, &mut without);
        (s, props)
    }

    pub fn element_count(&self) -> usize {
        self.styles.iter().filter(|s| s.is_some()).count()
    }
}

/// The sheets and the screen styles were computed for.
#[derive(Clone)]
pub(crate) struct StylesOrigin(Arc<Vec<Stylesheet>>, Arc<ShadowSheets>, crate::media::MediaContext);

impl PartialEq for StylesOrigin {
    fn eq(&self, o: &Self) -> bool {
        Arc::ptr_eq(&self.0, &o.0) && Arc::ptr_eq(&self.1, &o.1) && self.2 == o.2
    }
}

struct Matched<'a> {
    rules: Vec<IndexedRule<'a>>,
    inline: Vec<Declaration>,
    /// Presentational hints from legacy attributes (`bgcolor`, `width`, `align`…).
    hints: Vec<Declaration>,
}

/// Computes styles for every element. `author` sheets are in cascade order (imports
/// already spliced in before the sheet that imports them).
fn build_indexes<'a, const N: usize>(
    doc: &Document,
    author: &[&'a Stylesheet],
    ctx: &StyleContext,
    pseudos: [Option<PseudoElement>; N],
) -> [RuleIndex<'a>; N] {
    let mut indexes = pseudos.map(RuleIndex::of);
    let mut to = Indexing::new(&mut indexes, ctx);
    to.add_sheet(ua_sheet(), Origin::UserAgent);
    if !doc.has_doctype {
        to.add_sheet(quirks_sheet(), Origin::UserAgent);
    }
    for s in author.iter().filter(|s| s.applies(&ctx.media)) {
        to.add_sheet(s, if s.over_all { Origin::UserAgent } else { Origin::Author });
    }
    to.order_layers();
    indexes
}

/// The sheets of each shadow tree, by its root.
type ShadowSheets = Vec<(NodeId, Vec<Arc<Stylesheet>>)>;

/// The stylesheets of each shadow tree: its `<style>` elements and the sheets it adopted,
/// parsed (and cached, as every instance of a component usually carries the same styles).
fn shadow_sheets(doc: &Document) -> ShadowSheets {
    use std::sync::{Mutex, OnceLock};
    static CACHE: OnceLock<Mutex<HashMap<String, Arc<Stylesheet>>>> = OnceLock::new();
    fn parsed(cache: &Mutex<HashMap<String, Arc<Stylesheet>>>, text: &str) -> Arc<Stylesheet> {
        let mut c = cache.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(s) = c.get(text) {
            return s.clone();
        }
        if c.len() > 512 {
            c.clear();
        }
        let s = Arc::new(parse_stylesheet(text));
        c.insert(text.to_string(), s.clone());
        s
    }
    if !doc.has_shadow_roots() {
        return Vec::new();
    }
    let cache = CACHE.get_or_init(Default::default);
    let mut out = Vec::new();
    for host in doc.shadow_hosts().collect::<std::collections::BTreeSet<_>>() {
        let Some(root) = doc.shadow_root(host) else { continue };
        let mut sheets = Vec::new();
        for n in doc.descendants(root) {
            if doc.element(n).is_some_and(|e| &*e.name == "style") {
                sheets.push(parsed(cache, &doc.style_text(n)));
            }
        }
        sheets.extend(doc.adopted_sheets(root).map(|css| parsed(cache, css)));
        out.push((root, sheets));
    }
    out
}

/// The sheets of the shadow trees of `doc`, each once however many trees have it.
pub fn sheets_in_shadow_trees(doc: &Document) -> Vec<Arc<Stylesheet>> {
    let mut seen = std::collections::HashSet::new();
    let all = shadow_sheets(doc).into_iter().flat_map(|(_, sheets)| sheets);
    all.filter(|s| seen.insert(Arc::as_ptr(s))).collect()
}

/// The rules for elements, and for each of [`PSEUDOS`].
type Indexes<'a> = [RuleIndex<'a>; PSEUDOS.len()];

/// Rule indexes for every tree scope: the document's, and one per distinct set of
/// shadow-tree stylesheets (shared by every shadow root that has those sheets).
struct Scopes<'a> {
    doc: Indexes<'a>,
    shared: Vec<Indexes<'a>>,
    /// Shadow root → its entry in `shared`.
    shadows: HashMap<NodeId, usize>,
}

const PSEUDOS: [Option<PseudoElement>; 6] = [
    None,
    Some(PseudoElement::Before),
    Some(PseudoElement::After),
    Some(PseudoElement::Placeholder),
    Some(PseudoElement::Marker),
    Some(PseudoElement::Scrollbar),
];

impl<'a> Scopes<'a> {
    fn new(doc: &Document, author: &[&'a Stylesheet], ctx: &StyleContext, sheets: &'a [(NodeId, Vec<Arc<Stylesheet>>)]) -> Self {
        let doc_index = build_indexes(doc, author, ctx, PSEUDOS);
        let mut shared = Vec::new();
        let mut by_set: HashMap<Vec<usize>, usize> = HashMap::new();
        let mut shadows = HashMap::new();
        // The browser's own rules are for every tree. (Scripts could tell that a closed one is
        // styled, but not by what: they never see these sheets.)
        let of_all = || author.iter().copied().filter(|s| s.over_all);
        for (root, list) in sheets {
            let key: Vec<usize> = list.iter().map(|s| Arc::as_ptr(s) as usize).collect();
            let i = *by_set.entry(key).or_insert_with(|| {
                let refs: Vec<&'a Stylesheet> = list.iter().map(|s| &**s).chain(of_all()).collect();
                shared.push(build_indexes(doc, &refs, ctx, PSEUDOS));
                shared.len() - 1
            });
            shadows.insert(*root, i);
        }
        Scopes { doc: doc_index, shared, shadows }
    }

    fn scope_of(&self, root: NodeId) -> Option<&Indexes<'a>> {
        self.shadows.get(&root).map(|&i| &self.shared[i])
    }

    /// The rules matching `el` for `which` of [`PSEUDOS`]:
    /// its own tree's, plus `:host` rules of its shadow tree if it's a host and
    /// `::slotted` rules of the trees whose slots it's shown through.
    fn candidates(
        &self,
        doc: &Document,
        state: &ElementState,
        (el, around): (NodeId, &Ancestors),
        which: usize,
        out: &mut SmallVec<[IndexedRule<'a>; 32]>,
    ) {
        if self.shadows.is_empty() {
            self.doc[which].candidates(doc, state, el, around, out);
            return;
        }
        let tree = doc.tree_root(el);
        match self.scope_of(tree) {
            Some(s) => s[which].candidates(doc, &ElementState { tree: Some(tree), ..*state }, el, around, out),
            None => self.doc[which].candidates(doc, state, el, around, out),
        }
        let mut cross = |root: NodeId, origin: Origin, outer: u8, keep: &dyn Fn(&Selector) -> bool| {
            let document = (root == Document::ROOT).then_some(&self.doc);
            if let Some(s) = self.scope_of(root).or(document) {
                let mut extra = SmallVec::new();
                let state = ElementState { tree: document.is_none().then_some(root), ..*state };
                s[which].candidates(doc, &state, el, around, &mut extra);
                out.extend(extra.into_iter().filter(|r| r.origin == Origin::Author && keep(r.selector)).map(|mut r| {
                    (r.origin, r.outer) = (origin, outer);
                    r
                }));
            }
        };
        // What a component shows as its parts, the trees around it style too: over its own.
        if tree != Document::ROOT && doc.element(el).is_some_and(|e| e.attr("part").is_some()) {
            let out_of = |root: &NodeId| doc.shadow_host(*root).map(|h| doc.tree_root(h));
            for (i, root) in std::iter::successors(out_of(&tree), out_of).enumerate().take(200) {
                cross(root, Origin::Author, 1 + i as u8, &|s| s.combinators.contains(&crate::selector::Combinator::Part));
            }
        }
        if let Some(root) = doc.shadow_root(el) {
            cross(root, Origin::Shadow, 0, &|s| s.subject().pseudos.iter().any(|p| matches!(p, crate::selector::Pseudo::Host(_))));
        }
        // (A slot itself is not shown, what it is given is.)
        if doc.node(el).parent.is_some_and(|p| doc.shadow_root(p).is_some())
            && !(doc.element(el).is_some_and(|e| &*e.name == "slot") && doc.tree_root(el) != Document::ROOT)
        {
            for (i, slot) in doc.slots_of(el).enumerate() {
                let outer = u8::MAX - i.min(200) as u8;
                cross(doc.tree_root(slot), Origin::Shadow, outer, &|s| s.combinators.contains(&crate::selector::Combinator::Slotted));
            }
        }
    }
}

/// The element a node inherits from (its flat-tree parent).
pub(crate) fn style_parent(doc: &Document, id: NodeId) -> Option<NodeId> {
    if doc.has_shadow_roots() { doc.flat_parent(id).filter(|&p| doc.element(p).is_some()) } else { doc.parent_element(id) }
}

/// The elements that inherit from `id`: its children in the flat tree when there are
/// shadow roots (so inheritance follows what's rendered), the document's otherwise.
pub(crate) fn style_children(doc: &Document, id: NodeId, mut each: impl FnMut(NodeId)) {
    if doc.has_shadow_roots() {
        doc.flat_children(id).into_iter().filter(|&c| doc.element(c).is_some()).for_each(each);
    } else {
        doc.children(id).filter(|&c| doc.element(c).is_some()).for_each(&mut each);
    }
}

/// The rules for one element and its pseudo-elements.
struct MatchedElement<'a> {
    own: Matched<'a>,
    before: Vec<IndexedRule<'a>>,
    after: Vec<IndexedRule<'a>>,
    /// For the hint of a field, or the sign of a list item.
    part: Vec<IndexedRule<'a>>,
    scrollbar: Vec<IndexedRule<'a>>,
}

/// Selector matching: reads only the document and the index.
fn match_element<'a>(
    doc: &Document,
    scopes: &Scopes<'a>,
    state: &ElementState,
    (id, around): (NodeId, &Ancestors),
    found: &mut SmallVec<[IndexedRule<'a>; 32]>,
) -> Option<MatchedElement<'a>> {
    let e = doc.element(id)?;
    let mut matching = |which| {
        found.clear();
        scopes.candidates(doc, state, (id, around), which, found);
        found.to_vec()
    };
    let (rules, before, after) = (matching(0), matching(1), matching(2));
    let part = match &*e.name {
        "input" | "textarea" => matching(3),
        "li" | "summary" => matching(4),
        _ => Vec::new(),
    };
    let scrollbar = matching(5);
    let inline = e.attr("style").map(parse_style_attribute).unwrap_or_default();
    let hints = presentational_hints(doc, id);
    Some(MatchedElement { own: Matched { rules, inline, hints }, before, after, part, scrollbar })
}

/// An element's style and those of its generated content, if it has any.
struct ElementStyles {
    own: ComputedStyle,
    before: Option<ComputedStyle>,
    after: Option<ComputedStyle>,
    /// How many rules it took.
    rules: usize,
}

fn cascade_element(
    m: MatchedElement<'_>,
    (id, sizes): (NodeId, &Sizes),
    parent: &ComputedStyle,
    is_root: bool,
    root_font_size: f32,
    ctx: &StyleContext,
    room: &AtomicUsize,
) -> ElementStyles {
    let rules = m.own.rules.len() + m.before.len() + m.after.len() + m.part.len();
    let mut own = cascade_one(&m.own, parent, is_root, root_font_size, ctx, room);
    make_container(&mut own, id, sizes);
    let root_font_size = if is_root { own.rem() } else { root_font_size };
    // Generated content: the element is the pseudo-element's parent.
    let pseudo = |rules: Vec<IndexedRule<'_>>| {
        if rules.is_empty() {
            return None;
        }
        let m = Matched { rules, inline: Vec::new(), hints: Vec::new() };
        let s = cascade_one(&m, &own, false, root_font_size, ctx, room);
        (s.content.is_some() && s.display != Display::None).then_some(s)
    };
    let (before, after) = (pseudo(m.before), pseudo(m.after));
    if !m.part.is_empty() {
        let hint = m.part[0].selector.pseudo_element == Some(PseudoElement::Placeholder);
        let rules = Matched { rules: m.part, inline: Vec::new(), hints: Vec::new() };
        let s = cascade_one(&rules, &own, false, root_font_size, ctx, room);
        if hint {
            let color = Rgba { a: (f32::from(s.color.a) * s.opacity).round() as u8, ..s.color };
            let letters = |s: &ComputedStyle| (s.font_size, s.font_weight, s.font_style, s.letter_spacing);
            let other = letters(&s) != letters(&own) || s.font_family != own.font_family;
            let placeholder = Some((color, other.then(|| Arc::new(s))));
            own.look.make_mut().placeholder = placeholder;
        } else {
            let look = own.look.make_mut();
            look.marker = (s.color != own.color).then_some(ColorValue::Rgba(s.color));
            look.no_marker = s.display == Display::None || s.content.as_ref().is_some_and(|c| c.is_empty());
        }
    }
    let scrolls = |o: Overflow| matches!(o, Overflow::Auto | Overflow::Scroll);
    if !m.scrollbar.is_empty()
        && own.look.scrollbar == look::Scrollbar::Auto
        && (scrolls(own.overflow_x) || scrolls(own.overflow_y))
        && let Some(kind) = scrollbar_of(&m.scrollbar)
    {
        own.look.make_mut().scrollbar = kind;
    }
    ElementStyles { own, before, after, rules }
}

/// What `::-webkit-scrollbar` says: whether there is one at all, and whether it is thin.
fn scrollbar_of(rules: &[IndexedRule<'_>]) -> Option<look::Scrollbar> {
    let mut sorted: Vec<_> = rules.iter().collect();
    sorted.sort_by_key(|r| (r.selector.specificity, r.order));
    let ctx = LengthContext::new(16.0, 16.0, (1280.0, 800.0));
    let mut found = None;
    for d in sorted.iter().flat_map(|r| r.block.declarations()) {
        let size = matches!(d.name.as_str(), "width" | "height").then(|| values::length_percentage(&d.value, &ctx)).flatten();
        match (d.name.as_str(), keyword(&d.value).as_deref(), size) {
            ("display", Some("none"), _) => return Some(look::Scrollbar::None),
            (_, _, Some(l)) if l.px <= 0.0 && l.percent <= 0.0 => found = Some(look::Scrollbar::None),
            (_, _, Some(_)) => found = Some(look::Scrollbar::Thin),
            _ => {}
        }
    }
    found
}

/// What relative units mean in these containers, except the font size.
fn units_in(containers: &Option<Arc<Container>>, root_font_size: f32, media: &crate::media::MediaContext) -> LengthContext {
    let viewport = (media.width, media.height);
    let (container_width, container_height) = Container::units(containers, viewport);
    LengthContext { container_width, container_height, ..LengthContext::new(0.0, root_font_size, viewport) }
}

/// Lets what is in the element `id` ask about it, if its style says so.
fn make_container(s: &mut ComputedStyle, id: NodeId, sizes: &Sizes) {
    if s.container_type == ContainerType::Normal && s.container_name.is_none() {
        return;
    }
    s.containers = Some(Arc::new(Container {
        node: id,
        kind: s.container_type,
        names: s.container_name.clone().unwrap_or_default(),
        size: sizes.get(&id).copied(),
        font_size: s.font_size,
        custom: s.custom.clone(),
        outer: s.containers.take(),
    }));
}

/// Puts the modal dialogs in front, in order, and styles their backdrops.
fn style_top_layer(
    doc: &Document,
    author: &[&Stylesheet],
    ctx: &StyleContext,
    shadow: &[(NodeId, Vec<Arc<Stylesheet>>)],
    styles: &mut Styles,
) {
    styles.backdrop.clear();
    let room = AtomicUsize::new(MAX_CUSTOM);
    let root_font_size = doc.document_element().and_then(|r| styles.get(r)).map_or(16.0, |s| s.rem());
    for (i, id) in ctx.state.modals.iter().enumerate().filter_map(|(i, m)| Some((i, (*m)?))) {
        let Some(Some(style)) = styles.styles.get_mut(id.index()) else { continue };
        let s = Arc::make_mut(style);
        s.top_layer = i as u8 + 1;
        s.position = Position::Fixed;
        s.float = Float::None;
        s.display = s.display.blockify();
        let tree = doc.tree_root(id);
        let own: Option<Vec<&Stylesheet>> = shadow.iter().find(|(r, _)| *r == tree).map(|(_, l)| l.iter().map(|s| &**s).collect());
        let [index] = build_indexes(doc, own.as_deref().unwrap_or(author), ctx, [Some(PseudoElement::Backdrop)]);
        let mut rules = SmallVec::new();
        index.candidates(doc, &ctx.state, id, &Ancestors::UNKNOWN, &mut rules);
        let m = Matched { rules: rules.to_vec(), inline: Vec::new(), hints: Vec::new() };
        let mut b = cascade_one(&m, style, false, root_font_size, ctx, &room);
        if b.display != Display::None {
            b.top_layer = i as u8 + 1;
            b.backdrop_of = Some(id);
            styles.backdrop.insert(id, Arc::new(b));
        }
    }
}

pub fn compute_styles(doc: &Document, author: &[&Stylesheet], ctx: &StyleContext) -> Styles {
    resolve::Resolver::new(doc, author.iter().map(|s| (*s).clone()).collect(), ctx.media).styles(doc, ctx.state)
}

/// (cascade level, shadow tree and layer, specificity, nearness of the scope, source order, index in block),
/// declaration
type Rank = (u8, u64, u32, u32, u32, u32);
type Ranked<'a> = (Rank, &'a Declaration);

fn cascade_one(
    m: &Matched,
    parent: &ComputedStyle,
    is_root: bool,
    root_font_size: f32,
    ctx: &StyleContext,
    room: &AtomicUsize,
) -> ComputedStyle {
    let mut decls: SmallVec<[Ranked; 64]> = SmallVec::new();
    let mut asked: SmallVec<[(*const Within, bool); 4]> = SmallVec::new();
    for r in &m.rules {
        if let Some(w) = r.within {
            // (Many rules are in the same one.)
            let holds = asked.iter().find(|(x, _)| std::ptr::eq(*x, w)).map(|a| a.1).unwrap_or_else(|| {
                let (containers, custom) = (&parent.containers, &*parent.custom);
                let around = Around { containers, custom, root_font_size, media: &ctx.media };
                let holds = std::iter::successors(Some(w), |w| w.outer.as_deref())
                    .all(|w| if let Condition::Container(q) = &w.rule { q.matches(&around) } else { true });
                asked.push((w, holds));
                holds
            });
            if !holds {
                continue;
            }
        }
        for (k, d) in r.block.declarations().iter().enumerate() {
            // Shadow-tree rules reaching a host or slotted element lose to the outer
            // tree's normal rules and win over its important ones (CSS Scoping §3.3).
            let level = match (r.origin, d.important) {
                (Origin::UserAgent, false) => 0,
                (Origin::Shadow, false) => 1,
                (Origin::Author, false) => 2,
                (Origin::Author, true) => 4,
                (Origin::Shadow, true) => 5,
                (Origin::UserAgent, true) => 7,
            };
            // Of important ones, those in the first layer win.
            let layer = u64::from(r.outer) << 32 | u64::from(r.layer);
            let layer = if d.important { !layer } else { layer };
            decls.push(((level, layer, r.selector.specificity, r.near, r.order, k as u32), d));
        }
    }
    // Hints count as author declarations that every author rule overrides.
    for (k, d) in m.hints.iter().enumerate() {
        decls.push(((2, 0, 0, 0, 0, k as u32), d));
    }
    for (k, d) in m.inline.iter().enumerate() {
        decls.push(((if d.important { 6 } else { 3 }, 0, 0, 0, 0, k as u32), d));
    }
    decls.sort_by_key(|d| d.0);

    let mut s = ComputedStyle::inherit(parent);
    s.depth = parent.depth.saturating_add(1);

    // Custom properties first (they're inherited and feed var()).
    let mut custom: Option<CustomProperties> = None;
    for (i, (rank, d)) in decls.iter().enumerate() {
        if d.name.starts_with("--") {
            let map = custom.get_or_insert_with(|| CustomProperties::inherit(&parent.custom));
            let mut value = &d.value;
            let mut word = keyword(value);
            if word.as_deref() == Some("revert-layer") {
                // What the layer before says. (Not further, if that says the same.)
                let before = decls[..i].iter().rev().find(|(r, o)| o.name == d.name && !same_layer(r, rank));
                word = Some("unset".into());
                if let Some((_, o)) = before {
                    (value, word) = (&o.value, keyword(&o.value));
                }
            }
            let stays = map.registration(&d.name).is_some_and(|r| !r.inherits);
            let value = match word.as_deref() {
                Some("initial") => None,
                Some("unset" | "revert" | "revert-layer") if stays => None,
                Some("inherit" | "unset" | "revert" | "revert-layer") => parent.custom.get(&d.name).cloned(),
                _ => Some(Arc::new(value.clone())),
            };
            map.set(&d.name, value);
        }
    }
    if !parent.custom.single.is_empty() && custom.is_none() {
        s.custom = Arc::new(CustomProperties::inherit(&parent.custom));
    }
    if let Some(mut map) = custom {
        // Resolve var() inside custom properties so lookups are flat. Inherited ones are.
        let resolved: Vec<_> = map
            .own
            .iter()
            .chain(&map.single)
            .filter_map(|(k, v)| {
                let v = v.as_ref().filter(|v| has_var(v))?;
                let limit = MAX_SUBSTITUTED.min(room.load(Relaxed));
                let mut sub = Substitution { custom: &map, path: vec![k], left: limit, depth: 0 };
                let value = sub.run(v).ok().map(Arc::new);
                let used = limit - sub.left;
                take(room, used.saturating_sub(weight(v) + FREE));
                Some((k.clone(), value))
            })
            .collect();
        for (k, v) in resolved {
            map.set(&k, v);
        }
        s.custom = Arc::new(map);
    }

    // How large it all is, which lengths need to know.
    if let Some((_, d)) = decls.iter().rev().find(|(_, d)| d.name == "zoom") {
        let value = if has_var(&d.value) { substitute(&d.value, &s.custom, &mut MAX_SUBSTITUTED.clone()) } else { None };
        s.zoom_by(value.as_deref().or(Some(&d.value)).and_then(zoom).unwrap_or(1.0));
    }
    let units = units_in(&parent.containers, if is_root { ctx.media.font_size } else { root_font_size }, &ctx.media);
    let units = LengthContext { zoom: s.zoom, ..units };
    // Which side its colours are on, before there are any.
    for d in decls.iter().map(|d| d.1).filter(|d| d.name == "color-scheme") {
        let value = match has_var(&d.value) {
            true => substitute(&d.value, &s.custom, &mut MAX_SUBSTITUTED.clone()),
            false => Some(d.value.clone()),
        };
        s.color_scheme = match value.as_deref().map(|v| (keyword(v), v)) {
            Some((Some(k), _)) if k == "initial" => ColorScheme::default(),
            Some((Some(k), _)) if matches!(k.as_str(), "inherit" | "unset" | "revert" | "revert-layer") => parent.color_scheme,
            Some((_, v)) => ColorScheme::parse(v).unwrap_or(s.color_scheme),
            None => parent.color_scheme,
        };
    }
    s.dark = s.color_scheme.is_dark(ctx.media.dark);
    if is_root && s.dark {
        s.color = Rgba::WHITE;
    }
    let reverts = |d: &Declaration| {
        let word = values::single(&d.value).and_then(CV::ident);
        word.is_some_and(|w| w.eq_ignore_ascii_case("revert") || w.eq_ignore_ascii_case("revert-layer"))
    };
    let start = decls.iter().any(|(_, d)| reverts(d)).then(|| s.clone());
    match &start {
        None => declare(&mut s, decls.iter().map(|d| d.1), parent, (units, &ctx.media), None, |_| {}, &mut |_, _| None),
        Some(start) => Reverting { start, parent, units, media: &ctx.media, left: MAX_REVERTED }.declare(&mut s, &decls),
    }

    // Computed-value fixups.
    if s.zoom != 1.0 {
        // Pictures are as large as they are, times that.
        let zoom = s.zoom;
        let natural = |size: &mut BgSize| {
            if *size == BgSize::Auto {
                *size = BgSize::Natural(zoom);
            }
        };
        let mut mask = s.mask_size;
        natural(&mut mask);
        put!(s.mask_size, mask);
        if s.background_image.iter().any(Option::is_some) {
            let sizes = s.background_size.iter().copied().map(|mut b| {
                natural(&mut b);
                b
            });
            s.background_size = Layers::of(sizes.collect()).unwrap_or(Layers::one(BgSize::Auto));
        }
    }
    let own_look = |(rank, d): &Ranked| !matches!(rank.0, 0 | 7) && (d.name.starts_with("background") || d.name.starts_with("border"));
    s.native = s.appearance && !decls.iter().any(own_look);
    if s.width_limits != (None, None) {
        let (least, most) = s.width_limits;
        s.min_width = least.filter(|_| s.min_width.is_auto()).map_or(s.min_width, LPA::Lp);
        s.max_width = most.filter(|_| s.max_width.is_auto()).map_or(s.max_width, LPA::Lp);
    }
    turn_in_space(&mut s, parent);
    if s.look.clip.is_some() && !matches!(s.position, Position::Absolute | Position::Fixed) {
        s.look.make_mut().clip = None;
    }
    if s.inert {
        s.pointer_events = PointerEvents::None;
    }
    s.legacy_box &= matches!(s.display, Display::Flex | Display::InlineFlex);
    if s.legacy_box && s.legacy_box_vertical {
        s.flex_direction = FlexDirection::Column;
        if s.line_clamp.is_some() {
            s.display = if s.display == Display::Flex { Display::FlowRoot } else { Display::InlineBlock };
        }
    }
    if s.position == Position::Absolute || s.position == Position::Fixed {
        s.float = Float::None;
    }
    s.from_line = matches!(s.position, Position::Absolute | Position::Fixed) && s.display.is_inline_level();
    if is_root || s.float != Float::None || matches!(s.position, Position::Absolute | Position::Fixed) || parent.holds_items {
        s.display = s.display.blockify();
    }
    s.holds_items = match s.display {
        Display::Flex | Display::InlineFlex | Display::Grid | Display::InlineGrid => true,
        Display::Contents => parent.holds_items,
        _ => false,
    };
    // Beside an axis that scrolls, `visible` is `auto` (CSS Overflow §3.1); `clip` stays.
    let scrolls = |o: Overflow| !matches!(o, Overflow::Visible | Overflow::Clip);
    let with = |o: Overflow, other: Overflow| match o {
        Overflow::Visible if scrolls(other) => Overflow::Auto,
        o => o,
    };
    (s.overflow_x, s.overflow_y) = (with(s.overflow_x, s.overflow_y), with(s.overflow_y, s.overflow_x));
    for (style, width) in [
        (s.border_style.top, &mut s.border_width.top),
        (s.border_style.right, &mut s.border_width.right),
        (s.border_style.bottom, &mut s.border_width.bottom),
        (s.border_style.left, &mut s.border_width.left),
    ] {
        if matches!(style, BorderStyle::None | BorderStyle::Hidden) {
            *width = 0.0;
        }
    }
    s
}

/// Whether the user sees the back of it goes by how all that is in the same space is turned.
fn turn_in_space(s: &mut ComputedStyle, parent: &ComputedStyle) {
    let around = parent.look.turned.filter(|_| parent.look.keeps_space);
    if !(s.look.keeps_space || s.look.backface_hidden) && around.is_none() {
        return;
    }
    let own = s.transform.as_ref().map(|t| t.in_space());
    let turned = match (around, own) {
        (Some(a), Some(b)) => Some(crate::transform::turn_after(&a, &b)),
        (a, b) => a.or(b),
    };
    if s.look.turned != turned {
        s.look.make_mut().turned = turned;
    }
}

/// Whether two declarations are of the same cascade layer, important or not.
fn same_layer(a: &Rank, b: &Rank) -> bool {
    let layer = |r: &Rank| match r.0 {
        4 | 5 | 7 => (r.0, !r.1),
        // (Attributes that say how something looks are a layer below the first.)
        2 if r.4 == 0 => (8, 0),
        l => (l, r.1),
    };
    let origin = |l: u8| match l {
        0 | 7 => 0,
        1 | 5 => 1,
        2 | 4 => 2,
        l => l,
    };
    let (a, b) = (layer(a), layer(b));
    (origin(a.0), a.1) == (origin(b.0), b.1)
}

/// How often one element's style is worked out without some of its rules at most.
const MAX_REVERTED: usize = 50;

/// Applies declarations of which some want what there would be without them (`revert`,
/// `revert-layer`).
struct Reverting<'a> {
    /// The style before any is applied.
    start: &'a ComputedStyle,
    parent: &'a ComputedStyle,
    units: LengthContext,
    media: &'a crate::media::MediaContext,
    left: usize,
}

impl Reverting<'_> {
    fn declare(&mut self, s: &mut ComputedStyle, decls: &[Ranked]) {
        // For those of one layer the answer is the same.
        let mut known: Vec<(Rank, bool, Arc<ComputedStyle>)> = Vec::new();
        let (parent, units, media) = (self.parent, self.units, self.media);
        declare(s, decls.iter().map(|d| d.1), parent, (units, media), None, |_| {}, &mut |d, only_layer| {
            let i = decls.iter().position(|(_, o)| std::ptr::eq(*o, d))?;
            let rank = decls[i].0;
            if matches!(rank.0, 0 | 7) && !only_layer {
                return None;
            }
            if let Some(k) = known.iter().find(|k| k.1 == only_layer && (!only_layer || same_layer(&k.0, &rank))) {
                return Some(k.2.clone());
            }
            self.left = self.left.checked_sub(1)?;
            let rest: Vec<Ranked> = if only_layer {
                decls[..i].iter().filter(|(r, _)| !same_layer(r, &rank)).copied().collect()
            } else {
                decls.iter().filter(|(r, _)| r.0 == 0).copied().collect()
            };
            let mut without = self.start.clone();
            self.declare(&mut without, &rest);
            let without = Arc::new(without);
            known.push((rank, only_layer, without.clone()));
            Some(without)
        });
    }
}

/// How large `monospace` text is where nothing says so, by the usual text.
const MONOSPACE: f32 = 13.0 / 16.0;

/// Applies declarations, in order. `units`: what relative units mean, except the font
/// size; `work`: how many component values there is time to read; `set_name` hears of each
/// longhand that is set; `without`: the style there would be without the origin, or only the
/// layer (`true`), of a declaration.
fn declare<'a>(
    s: &mut ComputedStyle,
    decls: impl Iterator<Item = &'a Declaration> + Clone,
    parent: &ComputedStyle,
    (units, media): (LengthContext, &crate::media::MediaContext),
    mut work: Option<&mut usize>,
    mut set_name: impl FnMut(&str),
    without: &mut dyn FnMut(&Declaration, bool) -> Option<Arc<ComputedStyle>>,
) {
    static INITIAL: std::sync::LazyLock<ComputedStyle> = std::sync::LazyLock::new(ComputedStyle::initial);
    let initial = &*INITIAL;
    // Whether the last font size has a name, and whether anything was said of the font.
    let (mut named, mut font_said) = (false, false);
    // Or the size is that of a style where this was seen to.
    let mut seen_to = false;
    // Two passes: font properties first, so em units elsewhere see the final font-size, and
    // `color`, so that others see that.
    for pass in 0..2 {
        if pass == 1 && font_said && !s.font_absolute && !seen_to {
            // Text of one width has another size, unless one is said for it.
            let mono = |f: &[String]| matches!(f, [one] if one.eq_ignore_ascii_case("monospace"));
            match (mono(&s.font_family), mono(&parent.font_family)) {
                (true, was) if named || !was => s.font_size *= MONOSPACE,
                (false, true) if !named => s.font_size /= MONOSPACE,
                _ => {}
            }
        }
        if pass == 1 && s.font_size > 0.0 {
            s.font_size = s.font_size.max(media.min_font_size);
        }
        for d in decls.clone() {
            if d.name.starts_with("--") {
                continue;
            }
            let all = d.name == "all";
            let is_early = |name: &str| matches!(name, "font-size" | "font-family" | "color");
            // These set things in both.
            let both = all || d.name == "font";
            if (pass == 0) != is_early(&d.name) && !both {
                continue;
            }
            if let Some(w) = &mut work {
                **w = w.saturating_sub(1 + weight(&d.value));
                if **w == 0 {
                    return;
                }
            }
            let value: std::borrow::Cow<[CV]> = if has_var(&d.value) {
                match substitute(&d.value, &s.custom, work.as_deref_mut().unwrap_or(&mut MAX_SUBSTITUTED.clone())) {
                    Some(v) => std::borrow::Cow::Owned(v),
                    None => std::borrow::Cow::Owned(vec![CV::Token(Token::Ident("unset".into()))]),
                }
            } else {
                std::borrow::Cow::Borrowed(&d.value)
            };
            // What comes out of a `var()` can turn out to be nothing for this property.
            let filled = matches!(value, std::borrow::Cow::Owned(_));
            let lctx = LengthContext { font_size: s.font_size, ..units };
            let wide = keyword(&value).filter(|k| matches!(k.as_str(), "inherit" | "initial" | "unset" | "revert" | "revert-layer"));
            let dname = unprefix(&d.name);
            let reverted = wide.as_deref().filter(|w| w.starts_with("revert")).and_then(|w| without(d, w == "revert-layer"));
            let mut set = |name: &str, v: &[CV]| {
                if both && is_early(name) != (pass == 0) {
                    return;
                }
                if name == "font-size" {
                    seen_to = reverted.is_some();
                    named = keyword(v).is_some_and(|k| k == "initial" || FONT_SIZE_KEYWORDS.iter().any(|(n, _)| *n == k));
                }
                font_said |= name.starts_with("font-");
                set_name(name);
                let settled;
                // (The value first: that is quicker, and hardly any is.)
                let v = if crate::color::unsettled(v, s.dark)
                    && (name.contains("color") || matches!(name, "background-image" | "mask-image" | "box-shadow" | "fill" | "stroke"))
                {
                    settled = crate::color::settle(v, s.dark, if name == "color" { parent.color } else { s.color });
                    &settled
                } else {
                    v
                };
                if name == "font-size" {
                    // Sizes with a name go by the one the user wants.
                    if media.font_size != 16.0
                        && let Some(k) = keyword(v)
                        && let Some((_, px)) =
                            FONT_SIZE_KEYWORDS.iter().find(|(n, _)| *n == if k == "initial" { "medium" } else { k.as_str() })
                    {
                        (s.font_size, s.font_absolute) = (px * media.font_size / 16.0 * s.zoom, false);
                        return;
                    }
                }
                match keyword(v).as_deref() {
                    Some("inherit") => {
                        copy_longhand(name, s, parent);
                        s.inherits_more |= !is_inherited(name);
                    }
                    Some("initial") if name == "color" && s.dark => s.color = Rgba::WHITE,
                    Some("initial") => {
                        copy_longhand(name, s, initial);
                    }
                    Some("revert" | "revert-layer") if reverted.is_some() => {
                        let src = reverted.as_deref().expect("just seen");
                        copy_longhand(name, s, src);
                        s.inherits_more |= src.inherits_more;
                    }
                    Some("unset" | "revert" | "revert-layer") => {
                        let src = if is_inherited(name) { parent } else { initial };
                        copy_longhand(name, s, src);
                    }
                    _ => {
                        let lctx = if name == "font-size" { lctx } else { LengthContext { font_size: s.font_size, ..units } };
                        if !apply(name, v, s, parent, &lctx) && filled {
                            copy_longhand(name, s, if is_inherited(name) { parent } else { initial });
                        }
                    }
                }
            };
            // Mostly only a colour is said, which needs no lists of values for the others.
            if dname == "background" && wide.is_none() && values::color(&value).is_some() {
                set("background-color", &value);
                for name in &BACKGROUND[1..] {
                    set_name(name);
                    copy_longhand(name, s, initial);
                }
                continue;
            }
            let list = expand(dname, &value, wide.as_deref());
            let list = list.or_else(|| if filled { expand(dname, &ident_cv("unset"), Some("unset")) } else { None });
            match list {
                Some(list) => {
                    if let Some(w) = &mut work {
                        **w = w.saturating_sub(list.len());
                    }
                    list.iter().for_each(|(name, v)| set(name, v));
                }
                None => set(dname, &value),
            }
        }
    }
}

/// `zoom`: a number, a percentage, or `normal`.
fn zoom(v: &[CV]) -> Option<f32> {
    let by = match values::single(v)? {
        CV::Token(Token::Percentage(p)) => p / 100.0,
        c if c.ident().is_some() => 1.0,
        _ => values::number(v)?,
    };
    // (0 is as good as none.)
    (by >= 0.0).then_some(if by == 0.0 { 1.0 } else { by })
}

/// What `background` sets.
const BACKGROUND: [&str; 8] = [
    "background-color",
    "background-image",
    "background-position",
    "background-size",
    "background-repeat",
    "background-origin",
    "background-clip",
    "background-attachment",
];

/// What `<meta name=color-scheme>` in the head of document element `html` says.
fn meta_color_scheme(doc: &Document, html: NodeId) -> Option<&str> {
    let is = |n: &NodeId, name: &str| doc.element(*n).is_some_and(|e| &*e.name == name);
    let head = doc.children(html).find(|n| is(n, "head"))?;
    let metas = doc.children(head).filter(|n| is(n, "meta")).filter_map(|n| doc.element(n));
    let said = metas.filter(|e| e.attr("name").is_some_and(|n| n.trim().eq_ignore_ascii_case("color-scheme")));
    said.filter_map(|e| e.attr("content")).find(|c| ColorScheme::parse(&crate::parser::parse_values(c)).is_some())
}

/// HTML's "presentational hints": legacy attributes mapped to CSS (HTML §15.3).
fn presentational_hints(doc: &Document, id: NodeId) -> Vec<Declaration> {
    let Some(e) = doc.element(id) else { return Vec::new() };
    let name: &str = &e.name;
    let mut css = String::new();
    let mut add = |prop: &str, value: &str| {
        css.push_str(prop);
        css.push(':');
        css.push_str(value);
        css.push(';');
    };
    // `width="85%"`, `width=18` → CSS lengths; junk is ignored.
    let dim = |v: &str| -> Option<String> {
        let v = v.trim();
        let digits: String = v.chars().take_while(|c| c.is_ascii_digit() || *c == '.').collect();
        if digits.is_empty() {
            return None;
        }
        Some(match v[digits.len()..].trim() {
            rest if rest.starts_with('%') => format!("{digits}%"),
            // The attributes of an SVG are lengths like those of CSS: icons are `1em` large.
            unit @ ("em" | "ex" | "rem" | "pt" | "cm" | "mm" | "in") if name == "svg" => format!("{digits}{unit}"),
            _ => format!("{digits}px"),
        })
    };
    let color = |v: &str| -> String {
        let v = v.trim();
        // Legacy colours are often written without the '#'.
        if v.len() == 6 && v.chars().all(|c| c.is_ascii_hexdigit()) { format!("#{v}") } else { v.to_string() }
    };
    let is_cell = matches!(name, "td" | "th");
    if matches!(name, "body" | "table" | "tr" | "td" | "th" | "thead" | "tbody" | "tfoot")
        && let Some(v) = e.attr("bgcolor")
    {
        add("background-color", &color(v));
    }
    if matches!(name, "table" | "td" | "th" | "img" | "col" | "hr" | "iframe" | "video" | "object" | "embed" | "svg" | "input") {
        if let Some(w) = e.attr("width").and_then(dim) {
            add("width", &w);
        }
        if let Some(h) = e.attr("height").and_then(dim) {
            add("height", &h);
        }
    }
    // SVG's attributes are drawn as they are, unless they say `var()`.
    for a in &e.attrs {
        if a.value.contains("var(") && svg::is_property(&a.name) && !a.value.contains([';', '}']) {
            add(&a.name, &a.value);
        }
    }
    if let Some(a) = e.attr("align") {
        let a = a.trim().to_ascii_lowercase();
        match name {
            "table" | "img" | "iframe" | "object" | "embed" => match a.as_str() {
                "left" | "right" => add("float", &a),
                "center" if name == "table" => add("margin", "0 auto"),
                "middle" | "absmiddle" => add("vertical-align", "middle"),
                "top" | "bottom" => add("vertical-align", &a),
                _ => {}
            },
            "td" | "th" | "tr" | "tbody" | "thead" | "tfoot" | "div" | "p" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "caption" => {
                match a.as_str() {
                    // Browsers centre block children too for these.
                    "center" | "middle" => add("text-align", "-webkit-center"),
                    "left" | "right" | "justify" => add("text-align", &a),
                    _ => {}
                }
            }
            _ => {}
        }
    }
    if matches!(name, "td" | "th" | "tr" | "tbody" | "thead" | "tfoot")
        && let Some(v) = e.attr("valign")
    {
        add("vertical-align", v.trim());
    }
    if is_cell && e.attr("nowrap").is_some() {
        add("white-space", "nowrap");
    }
    // As many lines as it says it shows.
    if let Some(rows) = oxide_html::form::list_rows(doc, id) {
        add("height", &format!("calc({rows} * (1.2em + 2px))"));
    }
    if name == "table" {
        if let Some(s) = e.attr("cellspacing").and_then(dim) {
            add("border-spacing", &s);
        }
        if let Some(b) = e.attr("border").and_then(|b| b.trim().parse::<f32>().ok()).filter(|b| *b > 0.0) {
            add("border", &format!("{b}px outset gray"));
        }
    }
    if is_cell {
        // cellpadding and border live on the table but style its cells.
        if let Some(table) = doc.ancestors(id).find(|&a| doc.element(a).is_some_and(|t| &*t.name == "table")) {
            let t = doc.element(table).expect("filtered on element");
            if let Some(p) = t.attr("cellpadding").and_then(dim) {
                add("padding", &p);
            }
            if t.attr("border").and_then(|b| b.trim().parse::<f32>().ok()).is_some_and(|b| b > 0.0) {
                add("border", "1px inset gray");
            }
        }
    }
    match name {
        "font" => {
            if let Some(c) = e.attr("color") {
                add("color", &color(c));
            }
            if let Some(f) = e.attr("face") {
                add("font-family", f);
            }
            if let Some(s) = e.attr("size") {
                let s = s.trim();
                let base: i32 = 3;
                let n = if let Some(r) = s.strip_prefix('+') {
                    r.parse::<i32>().map(|d| base + d).ok()
                } else if let Some(r) = s.strip_prefix('-') {
                    r.parse::<i32>().map(|d| base - d).ok()
                } else {
                    s.parse().ok()
                };
                if let Some(n) = n {
                    let kw = ["x-small", "small", "medium", "large", "x-large", "xx-large", "xxx-large"];
                    add("font-size", kw[(n.clamp(1, 7) - 1) as usize]);
                }
            }
        }
        "html" => {
            if let Some(s) = meta_color_scheme(doc, id) {
                add("color-scheme", s);
            }
        }
        "body" => {
            if let Some(c) = e.attr("text") {
                add("color", &color(c));
            }
        }
        "hr" => {
            if let Some(h) = e.attr("size").and_then(dim) {
                add("height", &h);
            }
            if e.attr("noshade").is_some() {
                add("border-style", "solid");
            }
        }
        "ol" | "ul" | "li" => {
            if let Some(t) = e.attr("type") {
                let t = match t.trim() {
                    "1" => "decimal",
                    "a" => "lower-alpha",
                    "A" => "upper-alpha",
                    "i" => "lower-roman",
                    "I" => "upper-roman",
                    other => other,
                };
                add("list-style-type", t);
            }
        }
        _ => {}
    }
    // The shape a picture will have, before it is there.
    if matches!(name, "img" | "video")
        && let (Some(w), Some(h)) = (e.attr("width"), e.attr("height"))
        && let [Ok(w), Ok(h)] = [w, h].map(|v| v.trim().trim_end_matches("px").parse::<f32>())
        && w > 0.0
        && h > 0.0
        && (w / h).is_finite()
    {
        add("aspect-ratio", &format!("auto {w} / {h}"));
    }
    if css.is_empty() { Vec::new() } else { parse_style_attribute(&css) }
}

/// `background-size` / `mask-size`.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum BgSize {
    #[default]
    Auto,
    /// The same in what is zoomed: its own size, times this.
    Natural(f32),
    Cover,
    Contain,
    /// Width and height; `Auto` keeps the aspect ratio.
    Explicit(LPA, LPA),
}

/// The longhand a logical or prefixed name stands for.
pub fn physical(name: &str) -> &str {
    unprefix(name)
}

/// Maps `-webkit-` mask properties onto the standard names.
fn unprefix(name: &str) -> &str {
    match name {
        // These mean something else, or are only called that.
        "-webkit-line-clamp" | "-webkit-box-orient" | "-webkit-text-fill-color" => name,
        "-webkit-margin-start" => "margin-left",
        "-webkit-margin-end" => "margin-right",
        "-webkit-padding-start" => "padding-left",
        "-webkit-padding-end" => "padding-right",
        "-webkit-margin-before" => "margin-top",
        "-webkit-margin-after" => "margin-bottom",
        "-webkit-column-break-inside" | "page-break-inside" => "break-inside",
        // Logical properties, for text that runs from left to right and top to bottom.
        "inline-size" => "width",
        "block-size" => "height",
        "min-inline-size" => "min-width",
        "min-block-size" => "min-height",
        "max-inline-size" => "max-width",
        "max-block-size" => "max-height",
        "margin-inline-start" => "margin-left",
        "margin-inline-end" => "margin-right",
        "margin-block-start" => "margin-top",
        "margin-block-end" => "margin-bottom",
        "padding-inline-start" => "padding-left",
        "padding-inline-end" => "padding-right",
        "padding-block-start" => "padding-top",
        "padding-block-end" => "padding-bottom",
        "inset-inline-start" => "left",
        "inset-inline-end" => "right",
        "inset-block-start" => "top",
        "inset-block-end" => "bottom",
        "border-inline-start" => "border-left",
        "border-inline-end" => "border-right",
        "border-block-start" => "border-top",
        "border-block-end" => "border-bottom",
        "border-inline-start-width" => "border-left-width",
        "border-inline-end-width" => "border-right-width",
        "border-block-start-width" => "border-top-width",
        "border-block-end-width" => "border-bottom-width",
        "border-inline-start-style" => "border-left-style",
        "border-inline-end-style" => "border-right-style",
        "border-block-start-style" => "border-top-style",
        "border-block-end-style" => "border-bottom-style",
        "border-inline-start-color" => "border-left-color",
        "border-inline-end-color" => "border-right-color",
        "border-block-start-color" => "border-top-color",
        "border-block-end-color" => "border-bottom-color",
        "border-start-start-radius" => "border-top-left-radius",
        "border-start-end-radius" => "border-top-right-radius",
        "border-end-start-radius" => "border-bottom-left-radius",
        "border-end-end-radius" => "border-bottom-right-radius",
        "line-clamp" => "-webkit-line-clamp",
        n => match n.strip_prefix("-webkit-") {
            Some(own) if PREFIXED.iter().any(|p| own == *p || own.starts_with(p) && own.as_bytes().get(p.len()) == Some(&b'-')) => own,
            _ => n,
        },
    }
}

/// What browsers know with `-webkit-` before it as well, and what begins with that.
const PREFIXED: [&str; 29] = [
    "align-content",
    "align-items",
    "align-self",
    "animation",
    "appearance",
    "backdrop-filter",
    "backface-visibility",
    "background-clip",
    "background-origin",
    "background-size",
    "border-radius",
    "border-top-left-radius",
    "border-top-right-radius",
    "border-bottom-left-radius",
    "border-bottom-right-radius",
    "box-shadow",
    "box-sizing",
    "column",
    "columns",
    "filter",
    "flex",
    "justify-content",
    "mask",
    "text-decoration",
    "clip-path",
    "order",
    "transform",
    "transition",
    "opacity",
];

/// The first layer of an image list: a URL, or `None` for `none`/gradients.
fn bg_size(v: &[CV], ctx: &LengthContext) -> Option<BgSize> {
    let first = v.split(|c| matches!(c, CV::Token(Token::Comma))).next()?;
    let parts: Vec<&CV> = significant(first).collect();
    match parts.as_slice() {
        [k] if k.ident().is_some_and(|i| i.eq_ignore_ascii_case("cover")) => Some(BgSize::Cover),
        [k] if k.ident().is_some_and(|i| i.eq_ignore_ascii_case("contain")) => Some(BgSize::Contain),
        [k] if k.ident().is_some_and(|i| i.eq_ignore_ascii_case("auto")) => Some(BgSize::Auto),
        [w] => Some(BgSize::Explicit(values::lpa_from(w, ctx)?, LPA::Auto)),
        [w, h] => Some(BgSize::Explicit(values::lpa_from(w, ctx)?, values::lpa_from(h, ctx)?)),
        _ => None,
    }
}

fn bg_repeat(v: &[CV]) -> Option<(BgRepeat, BgRepeat)> {
    let first = v.split(|c| matches!(c, CV::Token(Token::Comma))).next()?;
    let kws: Vec<String> = significant(first).map(|c| c.ident().map(str::to_ascii_lowercase)).collect::<Option<_>>()?;
    match kws.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
        ["repeat-x"] => Some((BgRepeat::Repeat, BgRepeat::No)),
        ["repeat-y"] => Some((BgRepeat::No, BgRepeat::Repeat)),
        [k] => BgRepeat::parse(k).map(|r| (r, r)),
        [x, y] => Some((BgRepeat::parse(x)?, BgRepeat::parse(y)?)),
        _ => None,
    }
}

/// `<bg-position>`: keywords, lengths and edge offsets (`right 10px top`).
fn bg_position(v: &[CV], ctx: &LengthContext) -> Option<(LP, LP)> {
    let first = v.split(|c| matches!(c, CV::Token(Token::Comma))).next()?;
    crate::paint::position(&significant(first).collect::<Vec<_>>(), ctx)
}

impl Rare {
    fn initial() -> Self {
        Rare {
            width_limits: (None, None),
            in_ch: [0.0; 4],
            outline_width: 3.0,
            outline_style: BorderStyle::None,
            outline_color: ColorValue::CurrentColor,
            outline_offset: 0.0,
            svg: None,
            background_image: Layers::one(None),
            background_size: Layers::one(BgSize::Auto),
            background_position: Layers::one((LP::ZERO, LP::ZERO)),
            background_repeat: Layers::one((BgRepeat::Repeat, BgRepeat::Repeat)),
            background_origin: Layers::one(BgBox::Padding),
            background_clip: Layers::one(BgBox::Border),
            background_attachment: Layers::one(BgAttachment::Scroll),
            mask_image: None,
            mask_size: BgSize::Auto,
            mask_position: (LP::ZERO, LP::ZERO),
            mask_repeat: (BgRepeat::Repeat, BgRepeat::Repeat),
            transform: None,
            translate: None,
            rotate: None,
            scale: None,
            transform_origin: (LP { px: 0.0, percent: 50.0 }, LP { px: 0.0, percent: 50.0 }),
            backdrop_of: None,
            grid_template_columns: Usual::USUAL,
            grid_template_rows: Usual::USUAL,
            grid_template_areas: None,
            grid_auto_columns: Usual::USUAL,
            grid_auto_rows: Usual::USUAL,
            grid_auto_flow: Default::default(),
            grid_row_start: crate::grid::GridLine::Auto,
            grid_row_end: crate::grid::GridLine::Auto,
            grid_column_start: crate::grid::GridLine::Auto,
            grid_column_end: crate::grid::GridLine::Auto,
            column_count: None,
            column_width: None,
            column_rule_width: 3.0,
            column_rule_style: BorderStyle::None,
            column_rule_color: ColorValue::CurrentColor,
            column_fill_auto: false,
            column_span_all: false,
            content: None,
            counter_reset: None,
            counter_increment: None,
            counter_set: None,
            container_name: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::media::MediaContext;

    fn styles(html: &str, css: &str) -> (Document, Styles) {
        let doc = oxide_html::parse(html);
        let sheet = parse_stylesheet(css);
        let st = compute_styles(&doc, &[&sheet], &StyleContext::default());
        (doc, st)
    }

    fn by_id<'a>(doc: &Document, st: &'a Styles, id: &str) -> &'a ComputedStyle {
        let n = doc.descendants(Document::ROOT).find(|&n| doc.element(n).is_some_and(|e| e.id.as_deref() == Some(id))).unwrap();
        st.get(n).unwrap()
    }

    #[test]
    fn ua_defaults() {
        let (d, s) = styles("<h1 id=h>x</h1><p id=p><b id=b>y</b><a id=a href=#>z</a></p><head id=hd>", "");
        let h = by_id(&d, &s, "h");
        assert_eq!(h.display, Display::Block);
        assert_eq!(h.font_size, 32.0);
        assert_eq!(h.font_weight, 700);
        assert_eq!(h.margin.top, LPA::Lp(LP::px(32.0 * 0.67)));
        assert_eq!(by_id(&d, &s, "p").margin.top, LPA::Lp(LP::px(16.0)));
        assert_eq!(by_id(&d, &s, "b").font_weight, 700);
        let a = by_id(&d, &s, "a");
        assert_eq!(a.color, Rgba::rgb(0x0000ee));
        assert_eq!(a.text_decoration_line, DECORATION_UNDERLINE);
    }

    #[test]
    fn a_style_stays_small() {
        // Every element of a page holds one.
        let bytes = std::mem::size_of::<ComputedStyle>();
        assert!(bytes <= 700, "{bytes}");
    }

    #[test]
    fn what_few_set_is_not_copied_for_the_rest() {
        let (d, s) = styles(
            "<div id=a class=c><h1>x</h1><p>y <a href=#>z</a> <b>w</b></p><span>v</span><table><tr><td>t</td></tr></table></div>",
            "div.c { width: 100px; min-width: 1px; color: red; background: none; transform: none; content: normal; outline: none }",
        );
        let own: Vec<_> = d
            .descendants(Document::ROOT)
            .filter_map(|n| Some((d.element(n)?.name.to_string(), s.get(n)?)))
            .filter(|(_, st)| !st.rare.is_usual())
            .map(|(name, _)| name)
            .collect();
        assert_eq!(own, Vec::<String>::new());
        let (d, s) = styles("<p id=p>y</p>", "p { transform: scale(2) }");
        assert!(!by_id(&d, &s, "p").rare.is_usual());
    }

    #[test]
    fn specificity_order_and_importance() {
        let (d, s) = styles(
            r#"<div id=x class=c style="margin-left: 3px">t</div>"#,
            "#x { color: red } .c { color: blue } div { color: green !important } div { margin-left: 1px !important } div.c { margin-left: 2px }",
        );
        let x = by_id(&d, &s, "x");
        assert_eq!(x.color, Rgba::rgb(0x008000));
        assert_eq!(x.margin.left, LPA::Lp(LP::px(1.0)));
    }

    #[test]
    fn layers_come_in_the_order_they_are_named() {
        let left = |css: &str| {
            let (d, s) = styles("<div id=x class=c>t</div>", css);
            by_id(&d, &s, "x").margin.left.lp().unwrap().px
        };
        assert_eq!(left("div { margin-left: 1px } @layer a { #x { margin-left: 2px } }"), 1.0, "what is in no layer wins");
        assert_eq!(left("@layer a, b; @layer b { div { margin-left: 1px } } @layer a { #x { margin-left: 2px } }"), 1.0);
        assert_eq!(left("@layer a { #x { margin-left: 2px } } @layer b { div { margin-left: 1px } }"), 1.0);
        assert_eq!(left("@layer a { @layer in { #x { margin-left: 2px } } div { margin-left: 1px } }"), 1.0);
        assert_eq!(left("@layer a.in, b, a.last; @layer a.last { div { margin-left: 3px } } @layer b { div { margin-left: 4px } }"), 4.0);
        assert_eq!(left("@layer { #x { margin-left: 2px } } @layer { div { margin-left: 1px } }"), 1.0);
        let important = "@layer a { div { margin-left: 1px !important } } @layer b { #x { margin-left: 2px !important } }";
        assert_eq!(left(&format!("{important} #x {{ margin-left: 3px !important }}")), 1.0, "important ones the other way round");
        assert_eq!(
            left("@media print { @layer b; } @layer a, b; @layer a { #x { margin-left: 1px } } @layer b { div { margin-left: 2px } }"),
            2.0
        );
    }

    #[test]
    fn revert_goes_back() {
        let (d, s) = styles(
            "<h1 id=h width=5>x</h1><p id=p style='color: revert-layer; margin-left: revert'>y</p><i id=i>z</i>",
            "h1 { font-weight: 400; display: flex; margin: 0 } h1 { font-weight: revert; margin: revert; color: red }
             p { color: red; margin-left: 3px }
             @layer a { i { color: red; --v: 1; all: initial } } @layer b { i { color: lime; font-style: revert; --v: 2 } }
             @layer b { i { color: revert-layer; --v: revert-layer } } @layer c { i { font-size: revert-layer; font-size: revert-layer } }",
        );
        let h = by_id(&d, &s, "h");
        assert_eq!((h.font_weight, h.display, h.margin.top), (700, Display::Flex, LPA::Lp(LP::px(32.0 * 0.67))));
        let p = by_id(&d, &s, "p");
        assert_eq!((p.color, p.margin.left.lp().unwrap().px), (Rgba::rgb(0xff0000), 0.0));
        let i = by_id(&d, &s, "i");
        assert_eq!((i.color, i.font_style), (Rgba::BLACK, FontStyle::Italic));
        assert_eq!(crate::parser::to_css(i.custom.get("--v").unwrap()).trim(), "1");
    }

    #[test]
    fn scopes_hold_from_their_root_to_their_limit() {
        let html =
            "<div id=a class=s><p id=b>1</p><div id=c class=s><p id=d>2</p></div><div class=end><p id=e>3</p></div></div><p id=f>4</p>
                    <section id=o><style>@scope { p { width: 1px } :scope { width: 2px } }</style><p id=g></p></section>";
        let (d, s) = styles(
            html,
            "@scope (.s) to (.end) { p { color: lime } :scope { width: 4px } > p { margin-left: 5px } .s { height: 1px } }
             @scope (#c) { p { width: 1px } } @scope (#a) { p { width: 2px } }",
        );
        let get = |id| by_id(&d, &s, id);
        let green = |id| get(id).color == Rgba::rgb(0x00ff00);
        assert_eq!(["b", "d", "e", "f"].map(green), [true, true, false, false]);
        assert_eq!(["a", "c"].map(|i| get(i).width), [LPA::Lp(LP::px(4.0)); 2]);
        assert_eq!(["b", "d", "e"].map(|i| get(i).margin.left.lp().unwrap().px), [5.0, 5.0, 0.0]);
        assert_eq!(["a", "c"].map(|i| get(i).height.is_auto()), [true, false], "a scope's root isn't in it");
        assert_eq!(["b", "d"].map(|i| get(i).width), [LPA::Lp(LP::px(2.0)), LPA::Lp(LP::px(1.0))], "the nearer root wins");
        // (A sheet of the document's own knows where it is.)
        let base = url::Url::parse("https://a.example/").unwrap();
        let media = MediaContext::default();
        let all = crate::sheets::SheetStore::default().assemble(&d, &base, &media).sheets;
        let s = compute_styles(&d, &all.iter().collect::<Vec<_>>(), &StyleContext::default());
        assert_eq!(["o", "g", "f"].map(|i| by_id(&d, &s, i).width), [LPA::Lp(LP::px(2.0)), LPA::Lp(LP::px(1.0)), LPA::Auto]);
    }

    #[test]
    fn nth_child_counts_what_it_is_told_to() {
        let (d, s) = styles(
            "<ul><li id=a><li id=b class=x><li id=c><li id=d class=x><li id=e class='x y'></ul>",
            "li:nth-child(2 of .x) { width: 1px } :nth-last-child(1 of li:not(.y)) { height: 1px } li:nth-child(even of .x, #a) { top: 1px }",
        );
        let set = |f: fn(&ComputedStyle) -> LPA| ["a", "b", "c", "d", "e"].map(|i| u8::from(!f(by_id(&d, &s, i)).is_auto()));
        assert_eq!(set(|s| s.width), [0, 0, 0, 1, 0]);
        assert_eq!(set(|s| s.height), [0, 0, 0, 1, 0]);
        assert_eq!(set(|s| s.inset.top), [0, 1, 0, 0, 1]);
    }

    #[test]
    fn containers_are_asked_when_their_size_is_known() {
        let html = "<div id=o><div id=c><p id=p>x</p><div id=n><b id=b>y</b></div></div></div>";
        let css =
            "#o { container: outer / size; font-size: 20px } #c { container-type: inline-size } p::before { content: 'a'; width: 10cqw }
                   #n { container-name: n }
                   @container (min-width: 10em) { #p { width: 1px } } @container outer (height < 50px) { #p { height: 50cqi } }
                   @container (width > 100px) { @container n style(--none) { b { top: 1px } } b { left: 1px } }";
        let doc = oxide_html::parse(html);
        let sheet = parse_stylesheet(css);
        let ctx = StyleContext::default();
        let mut r = restyle::Restyler::default();
        let first = r.style(&doc, &[&sheet], &ctx);
        let id = |i: &str| doc.descendants(Document::ROOT).find(|&n| doc.element(n).is_some_and(|e| e.id.as_deref() == Some(i))).unwrap();
        assert!(by_id(&doc, &first, "p").width.is_auto(), "nothing is known yet");
        let found = |w: f32| [(id("o"), (400.0, 40.0)), (id("c"), (w, 10.0))];
        let s = r.settle(&doc, &first, &found(300.0)).unwrap();
        let p = by_id(&doc, &s, "p");
        assert_eq!((p.width, p.height), (LPA::Lp(LP::px(1.0)), LPA::Lp(LP::px(150.0))));
        assert_eq!(s.before(id("p")).unwrap().width, LPA::Lp(LP::px(30.0)));
        assert!(!by_id(&doc, &s, "b").inset.left.is_auto() && by_id(&doc, &s, "b").inset.top.is_auto());
        assert!(r.settle(&doc, &s, &found(300.0)).is_none(), "the same size makes no difference");
        let s = r.settle(&doc, &s, &found(120.0)).unwrap();
        assert!(by_id(&doc, &s, "p").width.is_auto() && by_id(&doc, &s, "b").inset.left.lp().is_some());
    }

    #[test]
    fn inheritance_em_and_rem() {
        let (d, s) = styles(
            "<html style='font-size: 20px'><div id=a style='font-size: 1.5em; padding: 1em 2rem'><span id=b>x</span></div>",
            "span { width: 50% }",
        );
        let a = by_id(&d, &s, "a");
        assert_eq!(a.font_size, 30.0);
        assert_eq!(a.padding.top, LP::px(30.0));
        assert_eq!(a.padding.left, LP::px(40.0));
        let b = by_id(&d, &s, "b");
        assert_eq!(b.font_size, 30.0);
        assert_eq!(b.width, LPA::Lp(LP { px: 0.0, percent: 50.0 }));
        // padding is not inherited
        assert_eq!(b.padding.top, LP::ZERO);
    }

    #[test]
    fn custom_properties_and_var() {
        let (d, s) = styles(
            "<div id=a><p id=b>x</p></div>",
            ":root { --brand: #d96b43; --gap: calc(var(--unit) * 2); --unit: 4px }
             #b { color: var(--brand); margin-top: var(--gap); padding-left: var(--missing, 7px); border-top-width: var(--missing) }",
        );
        let b = by_id(&d, &s, "b");
        assert_eq!(b.color, Rgba::rgb(0xd96b43));
        assert_eq!(b.margin.top, LPA::Lp(LP::px(8.0)));
        assert_eq!(b.padding.left, LP::px(7.0));
    }

    #[test]
    fn registered_properties_have_a_value_from_the_start() {
        let css = "@property --a { syntax: '<length>'; inherits: false; initial-value: 1px }
                   @property --b { syntax: '*'; inherits: true; initial-value: 2px }
                   @property --c { syntax: '<length>'; inherits: false }
                   * { width: var(--a); height: var(--b); margin-left: var(--c, 9px) }
                   div { --a: 5px; --b: 6px; --c: 7px } i { --a: inherit; --b: initial } b { --a: unset }";
        let doc = oxide_html::parse("<!doctype html><body><p></p><div><u></u><i></i><b><s></s></b></div>");
        let s = compute_styles(&doc, &[&parse_stylesheet(css)], &StyleContext::default());
        let of = |tag: &str| {
            let s = s.get(doc.find_element(tag).unwrap()).unwrap();
            [s.width, s.height, s.margin.left].map(|v| if let LPA::Lp(l) = v { l.px } else { -1.0 })
        };
        assert_eq!(of("p"), [1.0, 2.0, 9.0]);
        assert_eq!(of("div"), [5.0, 6.0, 7.0]);
        // (A rule without the initial value it needs doesn't count: `--c` is inherited.)
        assert_eq!(of("u"), [1.0, 6.0, 7.0]);
        assert_eq!(of("i"), [5.0, 2.0, 7.0]);
        assert_eq!((of("b"), of("s")), ([1.0, 6.0, 7.0], [1.0, 6.0, 7.0]));
    }

    #[test]
    fn custom_properties_that_lead_to_themselves_have_no_value() {
        // Wikipedia's icons set `--font-size-medium: var(--font-size-medium, 1rem)`.
        let (d, s) = styles(
            "<div id=a>x</div>",
            "#a { --s: var(--s, 9px); --x: var(--y, 9px); --y: var(--x, 9px); --out: var(--x, 3px); --none: var(--missing);
                  width: calc(var(--s, 1rem) + 4px); height: var(--y, 5px); margin-left: var(--out); margin-top: var(--none, 6px) }",
        );
        let a = by_id(&d, &s, "a");
        assert_eq!((a.width, a.height), (LPA::Lp(LP::px(20.0)), LPA::Lp(LP::px(5.0))));
        assert_eq!((a.margin.left, a.margin.top), (LPA::Lp(LP::px(3.0)), LPA::Lp(LP::px(6.0))));
    }

    /// Elements that set custom properties share the inherited ones instead of copying them.
    #[test]
    fn custom_properties_are_shared_down_the_tree() {
        let root: String = (0..100).map(|i| format!("--r{i}: {i}px; ")).collect();
        let css = format!(
            ":root {{ {root} --w: 1px }}
             #a {{ --own: var(--r7); --r8: initial }}
             #b {{ --own: inherit; --r9: 90px; --twice: calc(var(--r9) * 2) }}
             #c {{ --r9: unset; width: var(--r8, 5px); height: var(--own); margin-left: var(--twice); margin-right: var(--r9); margin-top: var(--r99) }}
             #d {{ --r9: 1px; margin-right: var(--r9) }}"
        );
        let (d, s) = styles("<div id=a><div id=b><div id=c>x</div></div></div><div id=d>y</div>", &css);
        let c = by_id(&d, &s, "c");
        assert_eq!((c.width, c.height), (LPA::Lp(LP::px(5.0)), LPA::Lp(LP::px(7.0))), "removed by #a; from #a through #b");
        assert_eq!((c.margin.left, c.margin.right), (LPA::Lp(LP::px(180.0)), LPA::Lp(LP::px(90.0))));
        assert_eq!(c.margin.top, LPA::Lp(LP::px(99.0)));
        assert_eq!(by_id(&d, &s, "d").margin.right, LPA::Lp(LP::px(1.0)));
        assert!(c.custom.own_len() < 10, "the root's aren't copied");
        let bases = ["c", "d"].map(|n| by_id(&d, &s, n).custom.inherited.clone().unwrap());
        assert!(Arc::ptr_eq(&bases[0], &bases[1]));
    }

    #[test]
    fn shorthands() {
        let (d, s) = styles(
            "<div id=a>x</div>",
            "#a { margin: 1px 2px; border: 2px solid red; border-left: none; background: url(x.png) #00f no-repeat;
                  font: italic bold 12px/1.5 'Helvetica Neue', Arial, sans-serif; flex: 1; text-decoration: underline red }",
        );
        let a = by_id(&d, &s, "a");
        assert_eq!(a.margin.left, LPA::Lp(LP::px(2.0)));
        assert_eq!(a.border_width.top, 2.0);
        assert_eq!(a.border_width.left, 0.0);
        assert_eq!(a.resolve_color(a.border_color.top), Rgba::rgb(0xff0000));
        assert_eq!(a.background(), Rgba::rgb(0x0000ff));
        assert_eq!(a.background_image.first.as_ref().and_then(|i| i.url()).map(|u| &**u), Some("x.png"));
        assert_eq!(a.font_size, 12.0);
        assert_eq!(a.font_weight, 700);
        assert_eq!(a.font_style, FontStyle::Italic);
        assert_eq!(a.line_height, LineHeight::Number(1.5));
        assert_eq!(a.font_family.as_slice(), ["Helvetica Neue", "Arial", "sans-serif"]);
        assert_eq!((a.flex_grow, a.flex_shrink, a.flex_basis), (1.0, 1.0, LPA::Lp(NO_SHARE)));
        assert_eq!(a.text_decoration_line, DECORATION_UNDERLINE);
    }

    /// What `getComputedStyle` says of an element with these declarations.
    fn said(declared: &str, names: &[&str]) -> Vec<String> {
        let (d, s) = styles("<div id=a>x</div>", &format!("#a {{ {declared} }}"));
        let of = |n: &&str| crate::serialize::property(by_id(&d, &s, "a"), n, &Default::default()).unwrap_or_default();
        names.iter().map(of).collect()
    }

    #[test]
    fn numbers_and_lengths_may_be_calculated() {
        let one = |n: &str, v: &str| said(&format!("font-size: 10px; {n}: {v}"), &[n]).remove(0);
        assert_eq!(one("font-weight", "clamp(400, 900, 700)"), "700");
        assert_eq!(one("line-height", "calc(24 / 16)"), "15px");
        assert_eq!((one("z-index", "max(2, 1 + 2)"), one("flex-grow", "abs(-2)")), ("3".into(), "2".into()));
        for (sum, px) in [
            ("round(up, 101px, 10px)", "110px"),
            ("round(14px, 10px)", "10px"),
            ("mod(-12px, 10px)", "8px"),
            ("rem(-12px, -10px)", "-2px"),
            ("calc(10px * pow(2, 3))", "80px"),
            ("calc(10px * sqrt(16))", "40px"),
            ("hypot(30px, 40px)", "50px"),
            ("calc(100px * sin(30deg))", "50px"),
            ("calc(100px * cos(0))", "100px"),
            ("calc(1px * sign(-4em))", "-1px"),
            ("calc(100px * tan(atan2(1px, 2px)))", "50px"),
        ] {
            assert_eq!(one("margin-left", sum), px, "{sum}");
        }
        for wrong in ["sqrt(4px)", "pow(2px, 2)", "mod(1px, 2)", "round(sideways, 1px, 2px)", "calc(1px / 0)"] {
            assert_eq!(one("margin-left", wrong), "0px", "{wrong}");
        }
    }

    #[test]
    fn the_order_of_font_and_its_parts_counts() {
        let all = ["font-size", "font-weight", "line-height"];
        assert_eq!(said("font: 700 20px/30px Arial; font-weight: 400", &all), ["20px", "400", "30px"]);
        assert_eq!(said("font-size: 40px; font: 700 20px/30px Arial", &all), ["20px", "700", "30px"]);
        assert_eq!(said("font: 700 20px/30px Arial; font-size: 2em", &all), ["32px", "700", "30px"]);
    }

    #[test]
    fn a_fixed_width_font_alone_is_smaller() {
        let (d, s) =
            styles("<pre id=a></pre><pre id=b></pre><pre id=c></pre>", "#b { font-family: Consolas, monospace } #c { font-size: 16px }");
        assert_eq!(["a", "b", "c"].map(|i| by_id(&d, &s, i).font_size), [13.0, 16.0, 16.0]);
    }

    #[test]
    fn prefixes_of_other_browsers_are_understood() {
        let names = ["user-select", "box-sizing", "position", "background-image"];
        let got = said(
            "-webkit-user-select: none; -webkit-box-sizing: border-box; position: -webkit-sticky; background: -webkit-linear-gradient(red, blue)",
            &names,
        );
        assert_eq!(got[..3], ["none", "border-box", "sticky"]);
        // Nothing is around the screen that would be in the way.
        assert_eq!(
            said("padding: env(safe-area-inset-top, 7px) calc(3px + env(who-knows, 4px))", &["padding-top", "padding-left"]),
            ["0px", "7px"]
        );
    }

    #[test]
    fn media_queries_and_blockification() {
        let doc = oxide_html::parse("<div id=f><span id=s>x</span></div><span id=fl>y</span>");
        let sheet = parse_stylesheet(
            "@media (max-width: 600px) { #f { display: none } } @media (min-width: 601px) { #f { display: flex } } #fl { float: left }",
        );
        let ctx = StyleContext { media: MediaContext { width: 1024.0, ..Default::default() }, ..Default::default() };
        let st = compute_styles(&doc, &[&sheet], &ctx);
        assert_eq!(by_id(&doc, &st, "f").display, Display::Flex);
        assert_eq!(by_id(&doc, &st, "s").display, Display::Block, "flex items are blockified");
        assert_eq!(by_id(&doc, &st, "fl").display, Display::Block, "floats are blockified");
        let narrow = StyleContext { media: MediaContext { width: 400.0, ..Default::default() }, ..Default::default() };
        let st = compute_styles(&doc, &[&sheet], &narrow);
        assert_eq!(by_id(&doc, &st, "f").display, Display::None);
    }

    #[test]
    fn invalid_background_shorthand_is_ignored() {
        let (d, s) = styles("<div id=a>x</div>", "#a { background: #f00 } #a { background: frobnicate(1) #00f }");
        assert_eq!(by_id(&d, &s, "a").background(), Rgba::rgb(0xff0000));
    }

    #[test]
    fn visible_overflow_beside_a_scrolling_axis_is_auto() {
        let of = |css: &str| {
            let doc = oxide_html::parse(&format!("<div style='{css}'></div>"));
            let styles = compute_styles(&doc, &[], &StyleContext::default());
            let s = styles.get(doc.find_element("div").unwrap()).unwrap();
            (s.overflow_x, s.overflow_y)
        };
        assert_eq!(of("overflow-y:hidden"), (Overflow::Auto, Overflow::Hidden));
        assert_eq!(of("overflow-x:auto;overflow-y:clip"), (Overflow::Auto, Overflow::Clip));
        assert_eq!(of("overflow-x:clip"), (Overflow::Clip, Overflow::Visible));
    }

    #[test]
    fn logical_properties_set_the_physical_ones() {
        let doc = oxide_html::parse(
            "<div style='padding-block-end:50%;margin-inline:auto 2px;inset-inline-start:3px;inset-block:4px;border-inline:1px solid red;
              border-block-end:2px solid;border-start-end-radius:5px;max-inline-size:9px;padding-left:1px;padding-inline-start:6px'></div>",
        );
        let styles = compute_styles(&doc, &[], &StyleContext::default());
        let s = styles.get(doc.find_element("div").unwrap()).unwrap();
        assert_eq!((s.padding.bottom.percent, s.padding.left.px), (50.0, 6.0));
        assert_eq!((s.margin.left, s.margin.right), (LPA::Auto, LPA::Lp(LP::px(2.0))));
        assert_eq!((s.inset.left, s.inset.top, s.inset.bottom), (LPA::Lp(LP::px(3.0)), LPA::Lp(LP::px(4.0)), LPA::Lp(LP::px(4.0))));
        let b = s.border_width;
        assert_eq!((b.left, b.right, b.top, b.bottom), (1.0, 1.0, 0.0, 2.0));
        assert_eq!(s.max_width, LPA::Lp(LP::px(9.0)));
        assert!(supports("margin-inline-start", "auto") && !supports("inset-inline", "red"));
    }

    #[test]
    fn grid_template_shorthands_expand() {
        let of = |shorthand: &str, longhands: &str| {
            let doc = oxide_html::parse(&format!("<div style='grid-auto-rows:9px;{shorthand}'></div><div style='{longhands}'></div>"));
            let styles = compute_styles(&doc, &[], &StyleContext::default());
            let [a, b] = doc.elements_by_tag("div").map(|n| styles.get(n).unwrap().clone()).collect::<Vec<_>>().try_into().unwrap();
            let grid = |s: &ComputedStyle| {
                let rows = (s.grid_template_rows.clone(), s.grid_auto_rows.clone(), s.grid_auto_flow);
                (rows, s.grid_template_columns.clone(), s.grid_auto_columns.clone(), s.grid_template_areas.clone())
            };
            assert_eq!(grid(&a), grid(&b), "{shorthand}");
        };
        // As Next.js's documentation lays itself out.
        of(
            "grid-template: \"a b\" [x] \"a c\" 1fr / minmax(5px, 1fr) 2px",
            "grid-auto-rows:9px;grid-template-areas:\"a b\" \"a c\";grid-template-rows:auto [x] 1fr;grid-template-columns:minmax(5px, 1fr) 2px",
        );
        of("grid-template: 1px 2px / 3px", "grid-auto-rows:9px;grid-template-rows:1px 2px;grid-template-columns:3px");
        of("grid-template: 1px", "grid-auto-rows:9px");
        of("grid: none", "");
        of("grid: \"a\" 5px / 6px", "grid-template-areas:\"a\";grid-template-rows:5px;grid-template-columns:6px");
        of("grid: auto-flow dense 4px / 1fr 2fr", "grid-auto-flow:dense;grid-auto-rows:4px;grid-template-columns:1fr 2fr");
        of("grid: 7px / auto-flow", "grid-template-rows:7px;grid-auto-flow:column");
    }

    #[test]
    fn grid_shorthands_expand() {
        use crate::grid::GridLine;
        let doc = oxide_html::parse(
            "<div id=a style='grid-area: main; place-items: center end'></div><div id=b style='grid-row: 2 / span 3; grid-column: 1'></div>",
        );
        let styles = compute_styles(&doc, &[], &StyleContext::default());
        let get = |id: &str| {
            let n = doc.descendants(Document::ROOT).find(|&n| doc.element(n).is_some_and(|e| e.id.as_deref() == Some(id))).unwrap();
            styles.get(n).unwrap().clone()
        };
        let a = get("a");
        let main = GridLine::Name("main".into());
        assert_eq!([&a.grid_row_start, &a.grid_column_start, &a.grid_row_end, &a.grid_column_end], [&main, &main, &main, &main]);
        assert_eq!((a.align_items, a.justify_items), (Alignment::Center, Alignment::End));
        let b = get("b");
        assert_eq!((b.grid_row_start.clone(), b.grid_row_end.clone()), (GridLine::Line(2), GridLine::Span(3)));
        assert_eq!((b.grid_column_start.clone(), b.grid_column_end.clone()), (GridLine::Line(1), GridLine::Auto));
    }

    #[test]
    fn backgrounds_have_layers() {
        let (d, s) = styles(
            "<div id=a>x</div><div id=b>x</div><div id=c>x</div>",
            "#a { background: url(1.png) no-repeat fixed, linear-gradient(red, blue) right 2px top / 10px content-box, url(3.png) padding-box border-box green }
             #b { background: red; background: url(1.png) red, url(2.png) }
             #c { background-image: url(1.png), none; background-clip: content-box; background-repeat: space, round no-repeat, repeat }",
        );
        let a = by_id(&d, &s, "a");
        let images: Vec<Option<&str>> = a.background_image.iter().map(|i| i.as_ref().and_then(|i| i.url()).map(|u| &**u)).collect();
        assert_eq!(images, [Some("1.png"), None, Some("3.png")]);
        assert_eq!(a.background(), Rgba::rgb(0x008000), "the last layer's colour");
        assert_eq!(*a.background_attachment.get(0), BgAttachment::Fixed);
        assert_eq!(*a.background_position.get(0), (LP::ZERO, LP::ZERO));
        assert_eq!(*a.background_position.get(1), (LP { px: -2.0, percent: 100.0 }, LP::ZERO));
        assert_eq!((*a.background_origin.get(1), *a.background_clip.get(1)), (BgBox::Content, BgBox::Content));
        assert_eq!((*a.background_origin.get(2), *a.background_clip.get(2)), (BgBox::Padding, BgBox::Border));
        assert_eq!(a.image_urls().collect::<Vec<_>>(), ["1.png", "3.png"]);
        assert_eq!(by_id(&d, &s, "b").background(), Rgba::rgb(0xff0000), "a colour before the last layer isn't valid");
        let c = by_id(&d, &s, "c");
        assert_eq!(*c.background_repeat.get(1), (BgRepeat::Round, BgRepeat::No));
        assert_eq!(crate::serialize::property(c, "background-repeat", &Default::default()).unwrap(), "space, round no-repeat, repeat");
        // However many there are, it takes no time to speak of.
        let t = std::time::Instant::now();
        let many = vec!["linear-gradient(red, blue)"; 20_000].join(",");
        let (d, s) = styles(
            "<div id=a>x</div>",
            &format!("#a {{ background: {many}, green; box-shadow: {} }}", vec!["1px 1px red"; 20_000].join(",")),
        );
        let a = by_id(&d, &s, "a");
        assert_eq!((a.background_image.iter().count(), a.background()), (crate::paint::MAX_LAYERS, Rgba::rgb(0x008000)));
        assert!(t.elapsed().as_secs() < 10, "{:?}", t.elapsed());
    }

    #[test]
    fn pictures_fit_and_boxes_have_ratios() {
        let (d, s) = styles(
            "<video id=v></video><div id=a>x</div><div id=b>x</div><img id=i width=40 height=20>",
            "#a { object-fit: cover; object-position: right 10px bottom; aspect-ratio: 16 / 9 }
             #b { aspect-ratio: 0/0 }",
        );
        assert_eq!(by_id(&d, &s, "v").object_fit, ObjectFit::Contain);
        let a = by_id(&d, &s, "a");
        assert_eq!(
            (a.object_fit, a.object_position),
            (ObjectFit::Cover, (LP { px: -10.0, percent: 100.0 }, LP { px: 0.0, percent: 100.0 }))
        );
        assert_eq!(a.aspect_ratio.value(), Some(16.0 / 9.0));
        assert_eq!(by_id(&d, &s, "b").aspect_ratio.value(), None);
        let i = by_id(&d, &s, "i").aspect_ratio;
        assert_eq!((i.auto, i.value()), (true, Some(2.0)), "from the attributes, until the picture is there");
        let of = |v: &str| AspectRatio::parse(&crate::parser::parse_values(v)).map(|r| (r.auto, r.value()));
        assert_eq!(of("auto"), Some((true, None)));
        assert_eq!(of("auto 2"), Some((true, Some(2.0))));
        assert_eq!(of("3 / 2 auto"), Some((true, Some(1.5))));
        for (v, want) in [("0", None), ("1/0", None), ("0/1", None), ("1e30", Some(1e12)), ("1/1e30", None)] {
            assert_eq!(of(v).unwrap().1, want, "{v}");
        }
        for bad in ["-1", "1/-1", "1 2", "none", "1/", "auto auto", "/2"] {
            assert_eq!(of(bad), None, "{bad}");
        }
        for (fit, want) in [
            (ObjectFit::Fill, (100.0, 100.0)),
            (ObjectFit::Contain, (100.0, 50.0)),
            (ObjectFit::Cover, (200.0, 100.0)),
            (ObjectFit::None, (40.0, 20.0)),
            (ObjectFit::ScaleDown, (40.0, 20.0)),
        ] {
            assert_eq!(fit.size((40.0, 20.0), (100.0, 100.0)), want, "{fit:?}");
        }
        assert_eq!(ObjectFit::Cover.size((0.0, 0.0), (10.0, 10.0)), (10.0, 10.0));
    }

    #[test]
    fn colour_schemes_follow_the_theme() {
        let of = |html: &str, css: &str, dark: bool| {
            let doc = oxide_html::parse(html);
            let sheet = parse_stylesheet(css);
            let ctx = StyleContext { media: MediaContext { dark, ..Default::default() }, ..Default::default() };
            let s = compute_styles(&doc, &[&sheet], &ctx);
            let a = by_id(&doc, &s, "a").clone();
            (a.dark, a.color, a.background())
        };
        let (white, black) = (Rgba::WHITE, Rgba::BLACK);
        let page = "<body><p id=a>x";
        let css = "p { background: light-dark(red, blue) }";
        let (red, blue) = (Rgba::rgb(0xff0000), Rgba::rgb(0x0000ff));
        assert_eq!(of(page, css, true), (false, black, red), "a page that says nothing is light");
        let both = format!(":root {{ color-scheme: light dark }} {css}");
        assert_eq!(of(page, &both, true), (true, white, blue));
        assert_eq!(of(page, &both, false), (false, black, red));
        let var = format!(":root {{ --s: dark; color-scheme: var(--s) }} {css}");
        assert_eq!(of(page, &var, false), (true, white, blue), "only made for the dark");
        let meta = "<head><meta name=color-scheme content='light dark'></head><body><p id=a>x";
        assert_eq!(of(meta, css, true), (true, white, blue));
        assert_eq!(of(meta, &format!(":root {{ color-scheme: light }} {css}"), true), (false, black, red), "the page's sheets win");
        let part = "p { color-scheme: dark; background: Canvas; color: CanvasText }";
        assert_eq!(of(page, part, false), (true, white, Rgba::rgb(crate::color::DARK_CANVAS)));
        // `currentcolor` in a mix is the element's, wherever its colour is said.
        let mixed = "p { background-color: color-mix(in srgb, currentColor 50%, transparent); color: #0000ff }";
        assert_eq!(of(page, mixed, false).2, Rgba { a: 128, ..blue });
    }

    #[test]
    fn background_and_mask_longhands() {
        let (d, s) = styles(
            "<div id=a>x</div><span id=b>y</span>",
            "#a { background: #eee url(i.png) no-repeat right 4px center / 16px auto }
             #b { -webkit-mask-image: url(m.svg); mask-size: contain; mask-position: center; mask-repeat: no-repeat }",
        );
        let a = by_id(&d, &s, "a");
        assert_eq!(a.background_image.first.as_ref().and_then(|i| i.url()).map(|u| &**u), Some("i.png"));
        assert_eq!(a.background_repeat.first, (BgRepeat::No, BgRepeat::No));
        assert_eq!(a.background_position.first.0, LP { px: -4.0, percent: 100.0 });
        assert_eq!(a.background_position.first.1, LP { px: 0.0, percent: 50.0 });
        assert_eq!(a.background_size.first, BgSize::Explicit(LPA::Lp(LP::px(16.0)), LPA::Auto));
        assert_eq!(a.background(), Rgba::rgb(0xeeeeee));
        let b = by_id(&d, &s, "b");
        assert_eq!(b.mask_image.as_ref().and_then(|i| i.url()).map(|u| &**u), Some("m.svg"));
        assert_eq!(b.mask_size, BgSize::Contain);
        assert_eq!(b.mask_repeat, (BgRepeat::No, BgRepeat::No));
    }

    #[test]
    fn moved_nodes_inherit_from_their_new_parent() {
        let mut doc = oxide_html::parse("<div style='color: red'></div>");
        let span = doc.create_element("span");
        let red = doc.find_element("div").unwrap();
        // Create a parent after the child, then move the child under it.
        let outer = doc.create_element("p");
        doc.insert_before(red, outer, None);
        doc.insert_before(outer, span, None);
        assert!(span < outer);
        let st = compute_styles(&doc, &[], &StyleContext::default());
        assert_eq!(st.get(span).unwrap().color, Rgba::rgb(0xff0000));
    }

    /// The size the user wants counts where the page says none, and for what goes by it.
    #[test]
    fn the_users_text_size() {
        let doc = oxide_html::parse("<p id=p>x</p><h1 id=h>y</h1><i id=i style='font-size:12px'>z</i><b id=b style='font-size:2px'>s</b>");
        let sheet = parse_stylesheet("@media (min-width: 40em) { #p { color: red } }");
        let media = MediaContext { width: 1000.0, font_size: 32.0, min_font_size: 9.0, ..Default::default() };
        let s = compute_styles(&doc, &[&sheet], &StyleContext { media, ..Default::default() });
        let size = |id| by_id(&doc, &s, id).font_size;
        assert_eq!((size("p"), size("h"), size("i"), size("b")), (32.0, 64.0, 12.0, 9.0));
        assert_ne!(by_id(&doc, &s, "p").color, Rgba::rgb(0xff0000), "40em are 1280px then");
    }

    #[test]
    fn zero_cellspacing_and_cellpadding() {
        let (d, s) = styles("<table id=t cellspacing=0 cellpadding=0><tr><td id=c>x</td></tr></table>", "");
        assert_eq!(by_id(&d, &s, "t").border_spacing, 0.0);
        assert_eq!(by_id(&d, &s, "c").padding.left, LP::ZERO);
    }

    #[test]
    fn zoom_makes_all_of_an_element_larger() {
        let css = "html { font-size: 10px } #a { zoom: 2; font-size: 1.5em; width: 10px; height: 2rem; line-height: 7px } \
                   #b { width: 10px; padding: 1em; zoom: 50% } #c { width: 4px } #d { zoom: var(--z); --z: 3; width: 1px }";
        let doc = oxide_html::parse("<div id=a><p id=b></p><p id=c></p></div><p id=d></p>");
        let styles = compute_styles(&doc, &[&parse_stylesheet(css)], &StyleContext::default());
        let of = |id: &str| {
            styles
                .get(doc.descendants(Document::ROOT).find(|n| doc.element(*n).is_some_and(|e| e.id.as_deref() == Some(id))).unwrap())
                .unwrap()
        };
        let px = |v: f32| LPA::Lp(LP::px(v));
        let a = of("a");
        assert_eq!((a.font_size, a.width, a.height, a.line_height), (30.0, px(20.0), px(40.0), LineHeight::Px(14.0)));
        let b = of("b");
        assert_eq!((b.font_size, b.width, b.padding.left, b.line_height), (15.0, px(10.0), LP::px(15.0), LineHeight::Px(7.0)));
        assert_eq!((of("c").width, of("d").width), (px(8.0), px(3.0)));
    }

    #[test]
    fn icons_as_large_as_a_letter() {
        let doc = oxide_html::parse("<body style='font-size:20px'><svg width=1em height=2></svg><img width=1em>");
        let styles = compute_styles(&doc, &[], &StyleContext::default());
        let of = |name: &str| {
            styles.get(doc.descendants(Document::ROOT).find(|n| doc.element(*n).is_some_and(|e| &*e.name == name)).unwrap()).unwrap()
        };
        assert_eq!((of("svg").width, of("svg").height), (LPA::Lp(LP::px(20.0)), LPA::Lp(LP::px(2.0))));
        assert_eq!(of("img").width, LPA::Lp(LP::px(1.0)));
    }

    #[test]
    fn presentational_hints_like_hacker_news() {
        let (d, s) = styles(
            "<center><table id=t width=\"85%\" cellspacing=0 cellpadding=2 bgcolor=\"#f6f6ef\"><tr><td id=c bgcolor=ff6600 valign=top nowrap>x</td></tr></table></center><font id=f color=red size=+1>y</font>",
            "",
        );
        let t = by_id(&d, &s, "t");
        assert_eq!(t.width, LPA::Lp(LP { px: 0.0, percent: 85.0 }));
        assert_eq!(t.background(), Rgba::rgb(0xf6f6ef));
        let c = by_id(&d, &s, "c");
        assert_eq!(c.background(), Rgba::rgb(0xff6600));
        assert_eq!(c.padding.left, LP::px(2.0));
        assert_eq!(c.vertical_align, VerticalAlign::Top);
        assert_eq!(c.white_space, WhiteSpace::Nowrap);
        let f = by_id(&d, &s, "f");
        assert_eq!(f.color, Rgba::rgb(0xff0000));
        assert_eq!(f.font_size, 18.0);
    }

    #[test]
    fn wide_keywords() {
        let (d, s) = styles(
            "<div id=a style='color: red; border: 1px solid'><p id=b>x</p></div>",
            "#b { color: initial; border-top-width: inherit; border-top-style: solid; margin: unset }",
        );
        let b = by_id(&d, &s, "b");
        assert_eq!(b.color, Rgba::BLACK);
        assert_eq!(b.border_width.top, 1.0);
        assert_eq!(b.margin.top, LPA::ZERO);
    }

    #[test]
    fn many_small_custom_properties_do_not_use_up_the_room() {
        let css: String = (0..200).map(|i| format!("--b{i}: var(--a, 1px) solid;")).collect();
        let sheet = parse_stylesheet(&format!("body {{ --a: 3px }} p {{ {css} width: var(--a) }}"));
        let doc = oxide_html::parse(&"<p></p>".repeat(50));
        let styles = compute_styles(&doc, &[&sheet], &StyleContext::default());
        assert_eq!(styles.room, MAX_CUSTOM);
        // (What doubles is counted.)
        let css: String = (1..12).map(|i| format!("--b{i}: var(--b{0}) var(--b{0});", i - 1)).collect();
        let sheet = parse_stylesheet(&format!("p {{ --b0: 1px; {css} }}"));
        assert!(compute_styles(&doc, &[&sheet], &StyleContext::default()).room < MAX_CUSTOM);
    }

    #[test]
    fn shadow_trees_have_their_own_styles() {
        let mut d = oxide_html::parse(
            "<p id=out>out</p><x-card id=host><span slot=t id=lt>light</span><b id=rest>rest</b><em id=unslotted slot=nowhere>x</em></x-card>",
        );
        let host = d.descendants(Document::ROOT).find(|&n| d.element(n).is_some_and(|e| e.id.as_deref() == Some("host"))).unwrap();
        let root = d.attach_shadow(host);
        d.set_inner_html(
            root,
            "<style>p { color: rgb(0, 0, 255) } :host { display: block; color: rgb(0, 128, 0); margin-top: 7px } \
             ::slotted(span) { color: rgb(255, 0, 255) } slot[name=t]::slotted(*) { font-weight: 700 }</style>\
             <p id=in>in</p><div id=wrap><slot name=t></slot><slot></slot></div>",
        );
        let sheet = parse_stylesheet("p { color: rgb(255, 0, 0) } x-card { margin-top: 3px } span { font-style: italic }");
        let s = compute_styles(&d, &[&sheet], &StyleContext::default());
        let get = |id: &str| {
            let n = (0..d.len() as u32).map(NodeId).find(|&n| d.element(n).is_some_and(|e| e.id.as_deref() == Some(id))).unwrap();
            s.get(n)
        };
        assert_eq!(get("out").unwrap().color, Rgba::rgb(0xff0000), "document rules apply outside");
        assert_eq!(get("in").unwrap().color, Rgba::rgb(0x0000ff), "shadow rules apply inside, document rules don't");
        let h = get("host").unwrap();
        assert_eq!(h.display, Display::Block, "`:host` styles the host");
        assert_eq!(h.color, Rgba::rgb(0x008000));
        assert_eq!(h.margin.top, LPA::Lp(LP::px(3.0)), "the outer tree wins over `:host`");
        let lt = get("lt").unwrap();
        assert_eq!(lt.color, Rgba::rgb(0xff00ff), "`::slotted` reaches assigned children");
        assert_eq!(lt.font_weight, 700);
        assert_eq!(lt.font_style, FontStyle::Italic, "outer rules still apply to slotted children");
        assert_eq!(get("rest").unwrap().color, Rgba::rgb(0x008000), "slotted children inherit through the slot");
        assert!(get("unslotted").is_none(), "children no slot takes aren't rendered");
    }

    #[test]
    fn rules_of_a_shadow_tree_are_about_that_tree_and_its_host() {
        let mut d = oxide_html::parse("<body class=dark><x-out id=host></x-out></body>");
        let by_id = |d: &Document, id: &str| {
            (0..d.len() as u32).map(NodeId).find(|&n| d.element(n).is_some_and(|e| e.id.as_deref() == Some(id))).unwrap()
        };
        let outer = d.attach_shadow(by_id(&d, "host"));
        d.set_inner_html(
            outer,
            "<style>:host { padding: 5px } :host p { margin: 1px } .dark p { width: 9px } x-out p { height: 9px } x-out > x-in { width: 8px }
             :host(.dark *) p { max-width: 7px } :is(:host) > p { min-width: 6px }</style><x-in id=in></x-in><p id=p>one</p>",
        );
        let inner = d.attach_shadow(by_id(&d, "in"));
        d.set_inner_html(inner, "<style>:host { margin: 3px }</style><i id=i>x</i>");
        let s = compute_styles(&d, &[], &StyleContext::default());
        let of = |id: &str| s.get(by_id(&d, id)).unwrap();
        let px = |v: f32| LPA::Lp(LP::px(v));
        assert_eq!((of("host").padding.top.px, of("in").padding.top.px), (5.0, 0.0), "a host in the tree isn't the tree's");
        assert_eq!((of("in").margin.top, of("host").margin.top), (px(3.0), px(0.0)));
        let p = of("p");
        assert_eq!(
            (p.margin.top, p.width, p.height, of("in").width),
            (px(1.0), LPA::Auto, LPA::Auto, LPA::Auto),
            "nothing outside is seen"
        );
        assert_eq!((p.max_width, p.min_width), (px(7.0), px(6.0)));
    }

    #[test]
    fn what_is_in_contents_is_an_item_of_the_container_around() {
        // The logo of web.dev: a `<picture>` without a box, in a flex container.
        let html = "<div><picture><img id=a></picture></div><p><picture><img id=b></picture></p>";
        let (d, s) = styles(html, "div { display: flex } picture { display: contents }");
        assert_eq!((by_id(&d, &s, "a").display, by_id(&d, &s, "b").display), (Display::Block, Display::InlineBlock));
    }

    #[test]
    fn what_a_variable_makes_invalid_is_unset() {
        // The tabs of web.dev, whose variables name others without `var()`.
        let (d, s) = styles(
            "<div style='color:rgb(1,1,1)'><p id=a>x</p></div>",
            "p { color: red; width: 5px; margin: 3px; --n: --other } #a { color: var(--n); width: var(--n); margin: var(--n) }",
        );
        let a = by_id(&d, &s, "a");
        assert_eq!((a.color, a.width, a.margin.top), (Rgba::rgb(0x010101), LPA::Auto, LPA::Lp(LP::ZERO)));
    }

    #[test]
    fn parts_of_components_are_styled_from_outside() {
        let mut doc = oxide_html::parse("<!doctype html><x-card class=c></x-card><p part=label id=out>x</p>");
        let host = doc.find_element("x-card").unwrap();
        let root = doc.attach_shadow(host);
        doc.set_inner_html(root, "<style>#l { color: rgb(1, 1, 1); width: 1px !important } x-in::part(deep) { width: 5px } :host::part(label) { height: 3px } .c::part(label) { height: 4px }</style><b id=l part='label big'>x</b><i id=n>x</i><x-in exportparts='deep: far'></x-in>");
        let inner = doc.descendants(root).find(|n| doc.element(*n).is_some_and(|e| &*e.name == "x-in")).unwrap();
        let deep = doc.attach_shadow(inner);
        doc.set_inner_html(deep, "<b part=deep>x</b>");
        let sheet = parse_stylesheet(
            ".c::part(label) { color: rgb(2, 2, 2); width: 2px !important } .d::part(label), .c::part(label none) { color: red }
             ::part(label big)::before { content: 'x' } .c::part(far) { height: 7px } .c::part(deep) { height: 9px } .c::part(label) i { color: red }",
        );
        let styles = compute_styles(&doc, &[&sheet], &StyleContext::default());
        let of = |root: NodeId, tag: &str| doc.descendants(root).find(|n| doc.element(*n).is_some_and(|e| &*e.name == tag)).unwrap();
        let label = of(root, "b");
        let s = styles.get(label).unwrap();
        assert_eq!((s.color, s.width), (Rgba::rgb(0x020202), LPA::Lp(LP::px(1.0))), "what is important inside stays");
        assert_eq!(s.height, LPA::Lp(LP::px(3.0)), "a component knows its own parts by its host only");
        assert!(styles.before(label).is_some());
        assert_ne!(styles.get(of(root, "i")).unwrap().color, Rgba::rgb(0x020202));
        assert_ne!(styles.get(of(Document::ROOT, "p")).unwrap().color, Rgba::rgb(0x020202));
        let s = styles.get(of(deep, "b")).unwrap();
        assert_eq!((s.width, s.height), (LPA::Lp(LP::px(5.0)), LPA::Lp(LP::px(7.0))));
    }

    #[test]
    fn slotted_reaches_through_slots_given_to_another_shadow_tree() {
        let mut d = oxide_html::parse("<x-out id=host><p id=a>one</p></x-out>");
        let by_id = |d: &Document, id: &str| {
            (0..d.len() as u32).map(NodeId).find(|&n| d.element(n).is_some_and(|e| e.id.as_deref() == Some(id))).unwrap()
        };
        let outer = d.attach_shadow(by_id(&d, "host"));
        d.set_inner_html(
            outer,
            "<style>.o::slotted(p) { height: 7px } .x::slotted(p) { height: 9px } ::slotted(p) { color: rgb(9, 9, 9) }</style>\
             <x-in id=in><slot class=o id=s></slot></x-in>",
        );
        let inner = d.attach_shadow(by_id(&d, "in"));
        d.set_inner_html(
            inner,
            "<style>.x::slotted(p) { color: rgb(1, 2, 3); width: 40px } ::slotted(*) { font-size: 2em }</style><slot class=x></slot>",
        );
        let s = compute_styles(&d, &[], &StyleContext::default());
        let (a, slot) = (s.get(by_id(&d, "a")).unwrap(), s.get(by_id(&d, "s")).unwrap());
        assert_eq!(a.width, LPA::Lp(LP::px(40.0)), "the inner tree's rules reach what its slot is given");
        assert_eq!(a.height, LPA::Lp(LP::px(7.0)), "each tree's rules look at its own slot");
        assert_eq!(a.color, Rgba::rgb(0x090909), "the outer tree wins");
        assert_eq!((slot.font_size, a.font_size), (16.0, 32.0), "a slot that is given on isn't styled itself");
    }
}

/// `CSS.supports(property, value)`: whether the cascade understands the declaration.
/// It answers for what Oxide implements, so a page can tell what it may rely on
/// (custom properties take any value; CSS-wide keywords count for known properties).
pub fn supports(property: &str, value: &str) -> bool {
    supports_value(&property.trim().to_ascii_lowercase(), &crate::parser::parse_values(value.trim()))
}

pub(crate) fn supports_value(name: &str, v: &[CV]) -> bool {
    if name.starts_with("--") {
        return true;
    }
    if v.iter().all(CV::is_ws) {
        return false;
    }
    let initial = ComputedStyle::initial();
    let ctx = LengthContext::new(16.0, 16.0, (1280.0, 800.0));
    let dname = unprefix(name);
    // (What a `var()` comes to is known only where it is used.)
    if has_var(v) {
        return supports_value(name, &ident_cv("unset"));
    }
    let wide = keyword(v).filter(|k| matches!(k.as_str(), "inherit" | "initial" | "unset" | "revert" | "revert-layer"));
    if let Some(w) = wide {
        // A known property: every longhand it sets can be copied.
        let items = expand(dname, v, Some(&w)).unwrap_or_else(|| vec![(dname.to_string(), v.to_vec())]);
        let mut s = ComputedStyle::initial();
        return !items.is_empty() && items.iter().all(|(n, _)| copy_longhand(n, &mut s, &initial));
    }
    let items = match expand(dname, v, None) {
        Some(list) if !list.is_empty() => list,
        Some(_) => return false,
        None => vec![(dname.to_string(), v.to_vec())],
    };
    let mut s = ComputedStyle::initial();
    items.iter().all(|(n, v)| apply(n, v, &mut s, &initial, &ctx))
}

#[cfg(test)]
mod supports_tests {
    #[test]
    fn supports_answers_for_what_the_cascade_implements() {
        assert!(super::supports("display", "flex"));
        assert!(super::supports("margin", "1px 2px"));
        assert!(super::supports("--anything", "{ whatever }"));
        assert!(super::supports("color", "inherit"));
        assert!(!super::supports("display", "not-a-display"));
        assert!(super::supports("clip-path", "inset(0 0 0 0)"));
        assert!(super::supports("-webkit-filter", "blur(2px)"));
        assert!(!super::supports("clip-path", "nonsense"));
        assert!(super::supports("-webkit-backdrop-filter", "blur(2px)"));
        assert!(super::supports("mix-blend-mode", "multiply") && !super::supports("mix-blend-mode", "mix"));
        assert!(!super::supports("no-such-property", "1px"));
    }
}
