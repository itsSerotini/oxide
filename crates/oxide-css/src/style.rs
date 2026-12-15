//! The cascade: from DOM + stylesheets to a [`ComputedStyle`] per element.
//!
//! 1. Rules are bucketed by their subject's id / class / tag (like Servo's SelectorMap),
//!    with media queries evaluated once up front.
//! 2. Selector matching runs in parallel across elements (rayon); it only reads the DOM.
//! 3. A sequential pass in tree order sorts each element's declarations by origin,
//!    importance, specificity and source order, resolves custom properties and `var()`,
//!    expands shorthands and computes values against the parent (inheritance).

use std::collections::HashMap;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use oxide_html::{Atom, Document, NodeId};
use rayon::prelude::*;
use smallvec::SmallVec;


use crate::parser::{ComponentValue as CV, Declaration, Rule, Stylesheet, parse_style_attribute, parse_stylesheet};
use crate::selector::Selector;
use crate::tokenizer::Token;
use crate::values::{
    self, ColorValue, LengthContext, LengthPercentage as LP, LengthPercentageAuto as LPA, Rgba, keyword, significant,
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
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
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

keyword_enum!(Position { Static = "static", Relative = "relative", Absolute = "absolute", Fixed = "fixed", Sticky = "sticky" } default Static);
keyword_enum!(Float { None = "none", Left = "left", Right = "right" } default None);
keyword_enum!(Clear { None = "none", Left = "left", Right = "right", Both = "both" } default None);
keyword_enum!(BoxSizing { ContentBox = "content-box", BorderBox = "border-box" } default ContentBox);
keyword_enum!(BorderStyle {
    None = "none", Hidden = "hidden", Solid = "solid", Dashed = "dashed", Dotted = "dotted", Double = "double",
    Groove = "groove", Ridge = "ridge", Inset = "inset", Outset = "outset",
} default None);
keyword_enum!(Overflow { Visible = "visible", Hidden = "hidden", Clip = "clip", Scroll = "scroll", Auto = "auto" } default Visible);
keyword_enum!(Visibility { Visible = "visible", Hidden = "hidden", Collapse = "collapse" } default Visible);
keyword_enum!(FontStyle { Normal = "normal", Italic = "italic", Oblique = "oblique" } default Normal);
keyword_enum!(TextAlign {
    Start = "start", End = "end", Left = "left", Right = "right", Center = "center", Justify = "justify",
    WebkitCenter = "-webkit-center", MatchParent = "match-parent",
} default Start);
keyword_enum!(TextTransform { None = "none", Uppercase = "uppercase", Lowercase = "lowercase", Capitalize = "capitalize" } default None);
keyword_enum!(WhiteSpace {
    Normal = "normal", Pre = "pre", Nowrap = "nowrap", PreWrap = "pre-wrap", PreLine = "pre-line", BreakSpaces = "break-spaces",
} default Normal);
keyword_enum!(ListStyleType {
    None = "none", Disc = "disc", Circle = "circle", Square = "square", Decimal = "decimal",
    DecimalLeadingZero = "decimal-leading-zero", LowerAlpha = "lower-alpha", UpperAlpha = "upper-alpha",
    LowerLatin = "lower-latin", UpperLatin = "upper-latin", LowerRoman = "lower-roman", UpperRoman = "upper-roman",
    DisclosureOpen = "disclosure-open", DisclosureClosed = "disclosure-closed",
} default Disc);
keyword_enum!(ListStylePosition { Outside = "outside", Inside = "inside" } default Outside);
keyword_enum!(FlexDirection { Row = "row", RowReverse = "row-reverse", Column = "column", ColumnReverse = "column-reverse" } default Row);
keyword_enum!(FlexWrap { Nowrap = "nowrap", Wrap = "wrap", WrapReverse = "wrap-reverse" } default Nowrap);
keyword_enum!(Alignment {
    Normal = "normal", Stretch = "stretch", FlexStart = "flex-start", FlexEnd = "flex-end", Center = "center",
    Baseline = "baseline", Start = "start", End = "end", SelfStart = "self-start", SelfEnd = "self-end",
    SpaceBetween = "space-between", SpaceAround = "space-around", SpaceEvenly = "space-evenly",
    Left = "left", Right = "right", Auto = "auto",
} default Normal);
keyword_enum!(VerticalAlign {
    Baseline = "baseline", Top = "top", Middle = "middle", Bottom = "bottom", TextTop = "text-top",
    TextBottom = "text-bottom", Sub = "sub", Super = "super",
} default Baseline);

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

pub type CustomProperties = HashMap<String, Arc<Vec<CV>>>;

/// Computed values for one element. Lengths are in CSS px; percentages are kept for layout.
#[derive(Debug, Clone)]
pub struct ComputedStyle {
    pub display: Display,
    pub position: Position,
    pub float: Float,
    pub clear: Clear,
    pub inset: Sides<LPA>,
    pub z_index: Option<i32>,

    pub box_sizing: BoxSizing,
    pub width: LPA,
    pub height: LPA,
    pub min_width: LPA,
    pub min_height: LPA,
    pub max_width: Option<LP>,
    pub max_height: Option<LP>,
    pub margin: Sides<LPA>,
    pub padding: Sides<LP>,
    pub border_width: Sides<f32>,
    pub border_style: Sides<BorderStyle>,
    pub border_color: Sides<ColorValue>,
    /// top-left, top-right, bottom-right, bottom-left
    pub border_radius: [LP; 4],
    pub overflow_x: Overflow,
    pub overflow_y: Overflow,
    pub opacity: f32,
    pub visibility: Visibility,

    pub color: Rgba,
    pub background_color: ColorValue,
    pub background_image: Option<Arc<str>>,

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
    pub letter_spacing: f32,
    pub word_spacing: f32,
    pub vertical_align: VerticalAlign,
    pub list_style_type: ListStyleType,
    pub list_style_position: ListStylePosition,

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
    pub row_gap: LP,
    pub column_gap: LP,

    pub custom: Arc<CustomProperties>,
}

impl ComputedStyle {
    /// Initial values (CSS "initial" for every property).
    pub fn initial() -> Self {
        ComputedStyle {
            display: Display::Inline,
            position: Position::Static,
            float: Float::None,
            clear: Clear::None,
            inset: Sides::all(LPA::Auto),
            z_index: None,
            box_sizing: BoxSizing::ContentBox,
            width: LPA::Auto,
            height: LPA::Auto,
            min_width: LPA::Auto,
            min_height: LPA::Auto,
            max_width: None,
            max_height: None,
            margin: Sides::all(LPA::ZERO),
            padding: Sides::all(LP::ZERO),
            border_width: Sides::all(3.0),
            border_style: Sides::all(BorderStyle::None),
            border_color: Sides::all(ColorValue::CurrentColor),
            border_radius: [LP::ZERO; 4],
            overflow_x: Overflow::Visible,
            overflow_y: Overflow::Visible,
            opacity: 1.0,
            visibility: Visibility::Visible,
            color: Rgba::BLACK,
            background_color: ColorValue::Rgba(Rgba::TRANSPARENT),
            background_image: None,
            font_family: Arc::new(vec!["serif".into()]),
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
            letter_spacing: 0.0,
            word_spacing: 0.0,
            vertical_align: VerticalAlign::Baseline,
            list_style_type: ListStyleType::Disc,
            list_style_position: ListStylePosition::Outside,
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
            row_gap: LP::ZERO,
            column_gap: LP::ZERO,
            custom: Arc::new(HashMap::new()),
        }
    }

    /// Initial values for non-inherited properties, parent's for inherited ones.
    pub fn inherit(parent: &ComputedStyle) -> Self {
        ComputedStyle {
            visibility: parent.visibility,
            color: parent.color,
            font_family: parent.font_family.clone(),
            font_size: parent.font_size,
            font_weight: parent.font_weight,
            font_style: parent.font_style,
            line_height: parent.line_height,
            text_align: parent.text_align,
            text_transform: parent.text_transform,
            text_indent: parent.text_indent,
            white_space: parent.white_space,
            letter_spacing: parent.letter_spacing,
            word_spacing: parent.word_spacing,
            list_style_type: parent.list_style_type,
            list_style_position: parent.list_style_position,
            custom: parent.custom.clone(),
            ..Self::initial()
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

/// Copies one longhand from `src` (for `inherit` / `initial` / `unset`).
fn copy_longhand(name: &str, dst: &mut ComputedStyle, src: &ComputedStyle) -> bool {
    macro_rules! copy {
        ($($n:literal => $($f:ident).+),* $(,)?) => {
            match name {
                $($n => { dst.$($f).+ = src.$($f).+.clone(); true })*
                _ => false,
            }
        };
    }
    copy!(
        "display" => display, "position" => position, "float" => float, "clear" => clear,
        "top" => inset.top, "right" => inset.right, "bottom" => inset.bottom, "left" => inset.left,
        "z-index" => z_index, "box-sizing" => box_sizing, "width" => width, "height" => height,
        "min-width" => min_width, "min-height" => min_height, "max-width" => max_width, "max-height" => max_height,
        "margin-top" => margin.top, "margin-right" => margin.right, "margin-bottom" => margin.bottom, "margin-left" => margin.left,
        "padding-top" => padding.top, "padding-right" => padding.right, "padding-bottom" => padding.bottom, "padding-left" => padding.left,
        "border-top-width" => border_width.top, "border-right-width" => border_width.right,
        "border-bottom-width" => border_width.bottom, "border-left-width" => border_width.left,
        "border-top-style" => border_style.top, "border-right-style" => border_style.right,
        "border-bottom-style" => border_style.bottom, "border-left-style" => border_style.left,
        "border-top-color" => border_color.top, "border-right-color" => border_color.right,
        "border-bottom-color" => border_color.bottom, "border-left-color" => border_color.left,
        "overflow-x" => overflow_x, "overflow-y" => overflow_y, "opacity" => opacity, "visibility" => visibility,
        "color" => color, "background-color" => background_color, "background-image" => background_image,
        "font-family" => font_family, "font-size" => font_size, "font-weight" => font_weight, "font-style" => font_style,
        "line-height" => line_height, "text-align" => text_align, "text-decoration-line" => text_decoration_line,
        "text-decoration-color" => text_decoration_color, "text-transform" => text_transform, "text-indent" => text_indent,
        "white-space" => white_space, "letter-spacing" => letter_spacing, "word-spacing" => word_spacing,
        "vertical-align" => vertical_align, "list-style-type" => list_style_type, "list-style-position" => list_style_position,
        "flex-direction" => flex_direction, "flex-wrap" => flex_wrap, "flex-grow" => flex_grow, "flex-shrink" => flex_shrink,
        "flex-basis" => flex_basis, "order" => order, "justify-content" => justify_content, "align-items" => align_items,
        "align-self" => align_self, "align-content" => align_content, "row-gap" => row_gap, "column-gap" => column_gap,
    )
}

fn is_inherited(name: &str) -> bool {
    matches!(
        name,
        "visibility" | "color" | "font-family" | "font-size" | "font-weight" | "font-style" | "line-height"
            | "text-align" | "text-transform" | "text-indent" | "white-space" | "letter-spacing" | "word-spacing"
            | "list-style-type" | "list-style-position"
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

/// Expands a shorthand into longhands; `None` if `name` is not a shorthand.
fn expand(name: &str, v: &[CV], wide: Option<&str>) -> Option<Vec<(String, Vec<CV>)>> {
    let longhands: &[&str] = match name {
        "margin" => &["margin-top", "margin-right", "margin-bottom", "margin-left"],
        "padding" => &["padding-top", "padding-right", "padding-bottom", "padding-left"],
        "inset" => &["top", "right", "bottom", "left"],
        "border-width" => &["border-top-width", "border-right-width", "border-bottom-width", "border-left-width"],
        "border-style" => &["border-top-style", "border-right-style", "border-bottom-style", "border-left-style"],
        "border-color" => &["border-top-color", "border-right-color", "border-bottom-color", "border-left-color"],
        "overflow" => &["overflow-x", "overflow-y"],
        "gap" | "grid-gap" => &["row-gap", "column-gap"],
        "flex-flow" => &["flex-direction", "flex-wrap"],
        "list-style" => &["list-style-type", "list-style-position"],
        "text-decoration" => &["text-decoration-line", "text-decoration-color"],
        "background" => &["background-color", "background-image"],
        "flex" => &["flex-grow", "flex-shrink", "flex-basis"],
        "font" => &["font-style", "font-weight", "font-size", "line-height", "font-family"],
        "place-items" => &["align-items"],
        "place-content" => &["align-content", "justify-content"],
        "margin-block" => &["margin-top", "margin-bottom"],
        "margin-inline" => &["margin-left", "margin-right"],
        "padding-block" => &["padding-top", "padding-bottom"],
        "padding-inline" => &["padding-left", "padding-right"],
        "border" | "border-top" | "border-right" | "border-bottom" | "border-left" => &[],
        _ => return None,
    };
    if let Some(w) = wide {
        let kw = vec![CV::Token(Token::Ident(w.into()))];
        let names: Vec<String> = if longhands.is_empty() {
            border_longhands(name)
        } else {
            longhands.iter().map(|s| s.to_string()).collect()
        };
        return Some(names.into_iter().map(|n| (n, kw.clone())).collect());
    }
    let sig: Vec<&CV> = significant(v).collect();
    let pair = |a: &CV| vec![a.clone()];
    Some(match name {
        "margin" | "padding" | "inset" | "border-width" | "border-style" | "border-color" => {
            let [t, r, b, l] = sides_expand(v)?;
            longhands.iter().map(|s| s.to_string()).zip([t, r, b, l]).collect()
        }
        "margin-block" | "margin-inline" | "padding-block" | "padding-inline" | "overflow" | "gap" | "grid-gap"
        | "place-content" => {
            let (a, b) = match sig.as_slice() {
                [a] => (pair(a), pair(a)),
                [a, b] => (pair(a), pair(b)),
                _ => return Some(Vec::new()),
            };
            vec![(longhands[0].into(), a), (longhands[1].into(), b)]
        }
        "place-items" => vec![("align-items".into(), sig.first().map(|a| pair(a))?)],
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
                    Some(k) if ListStyleType::parse(k).is_some() => out.push(("list-style-type".into(), pair(c))),
                    _ => {} // list-style-image
                }
            }
            out
        }
        "text-decoration" => {
            let mut lines = Vec::new();
            let mut out = Vec::new();
            for c in sig {
                match c.ident().map(str::to_ascii_lowercase).as_deref() {
                    Some("underline" | "overline" | "line-through" | "none") => lines.push(c.clone()),
                    Some("solid" | "double" | "dotted" | "dashed" | "wavy") => {}
                    _ => {
                        if values::color_from(c).is_some() {
                            out.push(("text-decoration-color".into(), pair(c)));
                        }
                    }
                }
            }
            out.push((
                "text-decoration-line".into(),
                if lines.is_empty() { vec![CV::Token(Token::Ident("none".into()))] } else { lines },
            ));
            out
        }
        "background" => {
            // Colour and the first url(); positions/repeat/size arrive with painting.
            let mut color = vec![CV::Token(Token::Ident("transparent".into()))];
            let mut image = vec![CV::Token(Token::Ident("none".into()))];
            for c in sig {
                match c {
                    CV::Token(Token::Url(_)) => image = pair(c),
                    CV::Function { name, .. } if name == "url" => image = pair(c),
                    CV::Token(Token::Comma) => {
                        // Only the last layer may carry a colour; reset at each layer.
                        color = vec![CV::Token(Token::Ident("transparent".into()))];
                    }
                    // Gradients are valid images that aren't painted yet.
                    CV::Function { name, .. } if name.ends_with("gradient") || name == "image-set" => {}
                    // Position, size, repeat, attachment and box components.
                    CV::Token(Token::Dimension(..) | Token::Percentage(_) | Token::Number(_) | Token::Delim('/')) => {}
                    _ if c.ident().is_some_and(is_background_keyword) => {}
                    _ => {
                        if values::color_from(c).is_some() {
                            color = pair(c);
                        } else {
                            // Unknown component: the whole declaration is invalid.
                            return Some(Vec::new());
                        }
                    }
                }
            }
            vec![("background-color".into(), color), ("background-image".into(), image)]
        }
        "flex" => {
            let num = |c: &CV| matches!(c, CV::Token(Token::Number(_)));
            let (g, s, b): (Vec<CV>, Vec<CV>, Vec<CV>) = match sig.as_slice() {
                [k] if k.ident().is_some_and(|i| i.eq_ignore_ascii_case("none")) => {
                    (num_cv(0.0), num_cv(0.0), ident_cv("auto"))
                }
                [k] if k.ident().is_some_and(|i| i.eq_ignore_ascii_case("auto")) => {
                    (num_cv(1.0), num_cv(1.0), ident_cv("auto"))
                }
                [g] if num(g) => (pair(g), num_cv(1.0), num_cv(0.0)),
                [b] => (num_cv(1.0), num_cv(1.0), pair(b)),
                [g, s] if num(g) && num(s) => (pair(g), pair(s), num_cv(0.0)),
                [g, b] if num(g) => (pair(g), num_cv(1.0), pair(b)),
                [g, s, b] => (pair(g), pair(s), pair(b)),
                _ => return Some(Vec::new()),
            };
            vec![("flex-grow".into(), g), ("flex-shrink".into(), s), ("flex-basis".into(), b)]
        }
        "font" => font_shorthand(v)?,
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
    sides
        .iter()
        .flat_map(|s| ["width", "style", "color"].map(|p| format!("border-{s}-{p}")))
        .collect()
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
        && k.ident().is_some() {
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
                    && *n >= 1.0 && *n <= 1000.0 && i + 1 < sig.len() {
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
    let family: Vec<CV> = v
        .iter()
        .skip_while(|c| !std::ptr::eq(*c, sig.get(i).copied().unwrap_or(&CV::Token(Token::Whitespace))))
        .cloned()
        .collect();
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
fn apply(name: &str, v: &[CV], s: &mut ComputedStyle, parent: &ComputedStyle, ctx: &LengthContext) -> bool {
    let lp = |v: &[CV]| values::length_percentage(v, ctx);
    let lpa = |v: &[CV]| values::length_percentage_auto(v, ctx);
    macro_rules! set {
        ($field:expr, $val:expr) => {{
            match $val {
                Some(x) => {
                    $field = x;
                    true
                }
                None => false,
            }
        }};
    }
    match name {
        "display" => set!(s.display, display(v)),
        "position" => set!(s.position, kw_enum(v, Position::parse)),
        "float" => set!(s.float, kw_enum(v, |k| Float::parse(match k { "inline-start" => "left", "inline-end" => "right", k => k }))),
        "clear" => set!(s.clear, kw_enum(v, Clear::parse)),
        "top" => set!(s.inset.top, lpa(v)),
        "right" => set!(s.inset.right, lpa(v)),
        "bottom" => set!(s.inset.bottom, lpa(v)),
        "left" => set!(s.inset.left, lpa(v)),
        "z-index" => set!(
            s.z_index,
            if keyword(v).as_deref() == Some("auto") { Some(None) } else { values::number(v).map(|n| Some(n as i32)) }
        ),
        "box-sizing" => set!(s.box_sizing, kw_enum(v, BoxSizing::parse)),
        "width" | "inline-size" => set!(s.width, sizing(v, ctx)),
        "height" | "block-size" => set!(s.height, sizing(v, ctx)),
        "min-width" | "min-inline-size" => set!(s.min_width, sizing(v, ctx)),
        "min-height" | "min-block-size" => set!(s.min_height, sizing(v, ctx)),
        "max-width" | "max-inline-size" => {
            set!(s.max_width, if keyword(v).as_deref() == Some("none") { Some(None) } else { lp(v).map(Some) })
        }
        "max-height" | "max-block-size" => {
            set!(s.max_height, if keyword(v).as_deref() == Some("none") { Some(None) } else { lp(v).map(Some) })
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
        "color" => set!(
            s.color,
            values::color(v).map(|c| match c {
                ColorValue::Rgba(c) => c,
                ColorValue::CurrentColor => parent.color,
            })
        ),
        "background-color" => set!(s.background_color, values::color(v)),
        "background-image" => set!(
            s.background_image,
            match values::single(v) {
                Some(CV::Token(Token::Url(u))) => Some(Some(Arc::from(u.as_str()))),
                Some(CV::Function { name, args }) if name == "url" => match significant(args).next() {
                    Some(CV::Token(Token::String(u))) => Some(Some(Arc::from(u.as_str()))),
                    _ => None,
                },
                Some(c) if c.ident().is_some_and(|i| i.eq_ignore_ascii_case("none")) => Some(None),
                // Gradients etc. are valid but not painted yet.
                Some(CV::Function { .. }) => Some(None),
                _ => None,
            }
        ),
        "font-family" => set!(s.font_family, font_family(v).map(Arc::new)),
        "font-size" => {
            let size = match keyword(v).as_deref() {
                Some("smaller") => Some(parent.font_size / 1.2),
                Some("larger") => Some(parent.font_size * 1.2),
                Some(k) => FONT_SIZE_KEYWORDS.iter().find(|(n, _)| *n == k).map(|(_, px)| *px),
                None => {
                    // em and % refer to the parent's font size here.
                    let pctx = LengthContext { font_size: parent.font_size, ..*ctx };
                    values::length_percentage(v, &pctx).map(|l| l.resolve(parent.font_size))
                }
            };
            set!(s.font_size, size.filter(|s| *s >= 0.0))
        }
        "font-weight" => set!(s.font_weight, font_weight(v, parent.font_weight)),
        "font-style" => set!(s.font_style, values::significant(v).next().and_then(|c| c.ident()).and_then(|k| FontStyle::parse(&k.to_ascii_lowercase()))),
        "line-height" => set!(
            s.line_height,
            match values::single(v) {
                Some(c) if c.ident().is_some_and(|i| i.eq_ignore_ascii_case("normal")) => Some(LineHeight::Normal),
                Some(CV::Token(Token::Number(n))) if *n >= 0.0 => Some(LineHeight::Number(*n)),
                _ => lp(v).map(|l| LineHeight::Px(l.resolve(s.font_size))),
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
        "white-space" | "white-space-collapse" => set!(s.white_space, kw_enum(v, |k| WhiteSpace::parse(match k {
            "preserve" => "pre-wrap",
            "collapse" => "normal",
            k => k,
        }))),
        "letter-spacing" => set!(
            s.letter_spacing,
            if keyword(v).as_deref() == Some("normal") { Some(0.0) } else { values::single(v).and_then(|c| values::length_px(c, ctx)) }
        ),
        "word-spacing" => set!(
            s.word_spacing,
            if keyword(v).as_deref() == Some("normal") { Some(0.0) } else { values::single(v).and_then(|c| values::length_px(c, ctx)) }
        ),
        "vertical-align" => set!(s.vertical_align, kw_enum(v, VerticalAlign::parse)),
        "list-style-type" => set!(s.list_style_type, kw_enum(v, ListStyleType::parse)),
        "list-style-position" => set!(s.list_style_position, kw_enum(v, ListStylePosition::parse)),
        "flex-direction" => set!(s.flex_direction, kw_enum(v, FlexDirection::parse)),
        "flex-wrap" => set!(s.flex_wrap, kw_enum(v, FlexWrap::parse)),
        "flex-grow" => set!(s.flex_grow, values::number(v).filter(|n| *n >= 0.0)),
        "flex-shrink" => set!(s.flex_shrink, values::number(v).filter(|n| *n >= 0.0)),
        "flex-basis" => set!(
            s.flex_basis,
            match keyword(v).as_deref() {
                Some("content") => Some(LPA::Auto),
                _ => sizing(v, ctx),
            }
        ),
        "order" => set!(s.order, values::number(v).map(|n| n as i32)),
        "justify-content" => set!(s.justify_content, alignment(v)),
        "align-items" => set!(s.align_items, alignment(v)),
        "align-self" => set!(s.align_self, alignment(v)),
        "align-content" => set!(s.align_content, alignment(v)),
        "row-gap" => set!(s.row_gap, if keyword(v).as_deref() == Some("normal") { Some(LP::ZERO) } else { lp(v) }),
        "column-gap" => set!(s.column_gap, if keyword(v).as_deref() == Some("normal") { Some(LP::ZERO) } else { lp(v) }),
        "border-radius" => {
            // `a b c d [/ …]`: elliptical radii are reduced to their horizontal part.
            let horiz: Vec<CV> = v.iter().take_while(|c| !matches!(c, CV::Token(Token::Delim('/')))).cloned().collect();
            let Some([a, b, c, d]) = sides_expand(&horiz) else { return false };
            let r: Option<Vec<LP>> = [a, b, c, d].iter().map(|x| lp(x)).collect();
            set!(s.border_radius, r.map(|r| [r[0], r[1], r[2], r[3]]))
        }
        n => {
            if let Some(rest) = n.strip_prefix("margin-")
                && let Some(i) = side_index(rest) {
                    return match lpa(v) {
                        Some(x) => {
                            s.margin.set(i, x);
                            true
                        }
                        None => false,
                    };
                }
            if let Some(rest) = n.strip_prefix("padding-")
                && let Some(i) = side_index(rest) {
                    return match lp(v).filter(|l| l.px >= 0.0 && l.percent >= 0.0) {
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
                if let Some(i) = side_index(side) {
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

fn sizing(v: &[CV], ctx: &LengthContext) -> Option<LPA> {
    match keyword(v).as_deref() {
        // Intrinsic sizes behave like auto until layout supports them.
        Some("auto" | "min-content" | "max-content" | "fit-content" | "-webkit-fill-available" | "stretch") => Some(LPA::Auto),
        _ => values::length_percentage(v, ctx).filter(|l| l.px >= 0.0 || l.percent != 0.0).map(LPA::Lp),
    }
}

fn alignment(v: &[CV]) -> Option<Alignment> {
    // Ignore `safe`/`unsafe`/`first`/`last` prefixes.
    let kws: Vec<String> = significant(v).filter_map(|c| c.ident().map(str::to_ascii_lowercase)).collect();
    kws.iter().rev().find_map(|k| Alignment::parse(k))
}

// ---------------------------------------------------------------------------------------
// var()

fn substitute(v: &[CV], custom: &CustomProperties, depth: usize) -> Option<Vec<CV>> {
    if depth > 16 {
        return None; // cycle or absurd nesting
    }
    let mut out = Vec::with_capacity(v.len());
    for c in v {
        match c {
            CV::Function { name, args } if name == "var" => {
                let mut parts = args.splitn(2, |a| matches!(a, CV::Token(Token::Comma)));
                let var_name = significant(parts.next()?).next()?.ident()?;
                let fallback = parts.next();
                match custom.get(var_name) {
                    Some(val) => out.extend(substitute(val, custom, depth + 1)?),
                    None => out.extend(substitute(fallback?, custom, depth + 1)?),
                }
            }
            CV::Function { name, args } => {
                out.push(CV::Function { name: name.clone(), args: substitute(args, custom, depth)? });
            }
            CV::Block { open, contents } => {
                out.push(CV::Block { open: *open, contents: substitute(contents, custom, depth)? });
            }
            t => out.push(t.clone()),
        }
    }
    Some(out)
}

fn has_var(v: &[CV]) -> bool {
    v.iter().any(|c| match c {
        CV::Function { name, args } => name == "var" || has_var(args),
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
}

#[derive(Debug, Clone, Copy)]
#[derive(Default)]
pub struct StyleContext {
    pub media: crate::media::MediaContext,
}


#[derive(Clone, Copy)]
struct IndexedRule<'a> {
    selector: &'a Selector,
    decls: &'a [Declaration],
    origin: Origin,
    order: u32,
}

#[derive(Default)]
struct RuleIndex<'a> {
    by_id: HashMap<Atom, Vec<IndexedRule<'a>>>,
    by_class: HashMap<Atom, Vec<IndexedRule<'a>>>,
    by_tag: HashMap<Atom, Vec<IndexedRule<'a>>>,
    universal: Vec<IndexedRule<'a>>,
    count: usize,
}

impl<'a> RuleIndex<'a> {
    fn add_sheet(&mut self, sheet: &'a Stylesheet, origin: Origin, ctx: &StyleContext, order: &mut u32) {
        self.add_rules(&sheet.rules, origin, ctx, order);
    }

    fn add_rules(&mut self, rules: &'a [Rule], origin: Origin, ctx: &StyleContext, order: &mut u32) {
        for r in rules {
            match r {
                Rule::Style(sr) => {
                    *order += 1;
                    for sel in &sr.selectors {
                        if sel.pseudo_element.is_some() {
                            continue; // generated content arrives with layout
                        }
                        let ir = IndexedRule { selector: sel, decls: &sr.declarations, origin, order: *order };
                        let subj = sel.subject();
                        let bucket = if let Some(id) = &subj.id {
                            self.by_id.entry(id.clone()).or_default()
                        } else if let Some(c) = subj.classes.first() {
                            self.by_class.entry(c.clone()).or_default()
                        } else if let Some(t) = &subj.tag {
                            self.by_tag.entry(t.clone()).or_default()
                        } else {
                            &mut self.universal
                        };
                        bucket.push(ir);
                        self.count += 1;
                    }
                }
                Rule::Media { media, rules } => {
                    if media.matches(&ctx.media) {
                        self.add_rules(rules, origin, ctx, order);
                    }
                }
                Rule::Import { .. } => {}
            }
        }
    }

    fn candidates(&self, doc: &Document, el: NodeId, out: &mut SmallVec<[IndexedRule<'a>; 32]>) {
        let Some(e) = doc.element(el) else { return };
        let mut push = |list: &Vec<IndexedRule<'a>>| {
            for r in list {
                if r.selector.matches(doc, el) {
                    out.push(*r);
                }
            }
        };
        if let Some(id) = &e.id
            && let Some(l) = self.by_id.get(id) {
                push(l);
            }
        for c in &e.classes {
            if let Some(l) = self.by_class.get(c) {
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
li { display: list-item; }
table { display: table; border-spacing: 2px; border-collapse: separate; box-sizing: border-box; }
caption { display: table-caption; text-align: center; }
thead { display: table-header-group; vertical-align: middle; }
tbody { display: table-row-group; vertical-align: middle; }
tfoot { display: table-footer-group; vertical-align: middle; }
tr { display: table-row; vertical-align: inherit; }
td, th { display: table-cell; padding: 1px; vertical-align: inherit; }
th { font-weight: bold; text-align: -webkit-center; }
col { display: table-column; }
colgroup { display: table-column-group; }
img, input, button, select, textarea, video, canvas, iframe, embed, object, svg, meter, progress { display: inline-block; }
html { color: canvastext; background-color: canvas; font-family: serif; line-height: normal; }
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
code, kbd, samp, tt { font-size: 0.8125em; }
pre { font-size: 0.8125em; }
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
center { text-align: center; }
nobr { white-space: nowrap; }
fieldset { margin-left: 2px; margin-right: 2px; border: 2px groove gray; padding: 0.35em 0.75em 0.625em; }
legend { padding-left: 2px; padding-right: 2px; }
button, input, select, textarea { font-size: 13.333px; font-family: sans-serif; }
input, textarea, select { border: 2px inset #767676; padding: 1px 2px; background-color: field; }
button { border: 2px outset buttonface; padding: 1px 6px; background-color: buttonface; }
img { border-style: none; }
summary { display: list-item; list-style-type: disclosure-closed; }
details[open] > summary { list-style-type: disclosure-open; }
"#;

fn ua_sheet() -> &'static Stylesheet {
    static UA: OnceLock<Stylesheet> = OnceLock::new();
    UA.get_or_init(|| parse_stylesheet(UA_CSS))
}

/// Per-node computed styles plus cascade statistics.
pub struct Styles {
    styles: Vec<Option<Arc<ComputedStyle>>>,
    pub rules_indexed: usize,
    pub selectors_matched: usize,
    pub match_time: Duration,
    pub cascade_time: Duration,
}

impl Styles {
    pub fn get(&self, id: NodeId) -> Option<&ComputedStyle> {
        self.styles.get(id.index()).and_then(|s| s.as_deref())
    }

    pub fn get_arc(&self, id: NodeId) -> Option<&Arc<ComputedStyle>> {
        self.styles.get(id.index()).and_then(|s| s.as_ref())
    }

    pub fn element_count(&self) -> usize {
        self.styles.iter().filter(|s| s.is_some()).count()
    }
}

struct Matched<'a> {
    rules: SmallVec<[IndexedRule<'a>; 32]>,
    inline: Vec<Declaration>,
}

/// Computes styles for every element. `author` sheets are in cascade order (imports
/// already spliced in before the sheet that imports them).
pub fn compute_styles(doc: &Document, author: &[&Stylesheet], ctx: &StyleContext) -> Styles {
    let t0 = Instant::now();
    let mut index = RuleIndex::default();
    let mut order = 0;
    index.add_sheet(ua_sheet(), Origin::UserAgent, ctx, &mut order);
    for s in author {
        index.add_sheet(s, Origin::Author, ctx, &mut order);
    }

    // Parallel selector matching: read-only over the DOM and the index.
    let matched: Vec<Option<Matched>> = (0..doc.len() as u32)
        .into_par_iter()
        .map(|i| {
            let id = NodeId(i);
            let e = doc.element(id)?;
            let mut rules = SmallVec::new();
            index.candidates(doc, id, &mut rules);
            let inline = e.attr("style").map(parse_style_attribute).unwrap_or_default();
            Some(Matched { rules, inline })
        })
        .collect();
    let match_time = t0.elapsed();
    let selectors_matched = matched.iter().flatten().map(|m| m.rules.len()).sum();

    // Sequential cascade in tree order (parents have lower ids than children).
    let t1 = Instant::now();
    let initial = Arc::new(ComputedStyle::initial());
    let mut styles: Vec<Option<Arc<ComputedStyle>>> = vec![None; doc.len()];
    let mut root_font_size = 16.0;
    for (i, m) in matched.iter().enumerate() {
        let Some(m) = m else { continue };
        let id = NodeId(i as u32);
        let parent_style = doc.parent_element(id).and_then(|p| styles[p.index()].clone()).unwrap_or_else(|| initial.clone());
        let is_root = doc.node(id).parent == Some(Document::ROOT);
        let style = cascade_one(m, &parent_style, is_root, root_font_size, ctx);
        if is_root {
            root_font_size = style.font_size;
        }
        styles[i] = Some(Arc::new(style));
    }
    Styles {
        styles,
        rules_indexed: index.count,
        selectors_matched,
        match_time,
        cascade_time: t1.elapsed(),
    }
}

/// (cascade level, specificity, source order, index in block, declaration)
type Ranked<'a> = (u8, u32, u32, u32, &'a Declaration);

fn cascade_one(m: &Matched, parent: &ComputedStyle, is_root: bool, root_font_size: f32, ctx: &StyleContext) -> ComputedStyle {
    // (level, specificity, order, index) → declaration
    let mut decls: SmallVec<[Ranked; 64]> = SmallVec::new();
    for r in &m.rules {
        for (k, d) in r.decls.iter().enumerate() {
            let level = match (r.origin, d.important) {
                (Origin::UserAgent, false) => 0,
                (Origin::Author, false) => 1,
                (Origin::Author, true) => 3,
                (Origin::UserAgent, true) => 5,
            };
            decls.push((level, r.selector.specificity, r.order, k as u32, d));
        }
    }
    for (k, d) in m.inline.iter().enumerate() {
        decls.push((if d.important { 4 } else { 2 }, u32::MAX, u32::MAX, k as u32, d));
    }
    decls.sort_by_key(|(l, s, o, k, _)| (*l, *s, *o, *k));

    let mut s = ComputedStyle::inherit(parent);

    // Custom properties first (they're inherited and feed var()).
    let mut custom: Option<CustomProperties> = None;
    for (_, _, _, _, d) in &decls {
        if d.name.starts_with("--") {
            let map = custom.get_or_insert_with(|| (*parent.custom).clone());
            match keyword(&d.value).as_deref() {
                Some("initial") => {
                    map.remove(&d.name);
                }
                Some("inherit" | "unset") => match parent.custom.get(&d.name) {
                    Some(v) => {
                        map.insert(d.name.clone(), v.clone());
                    }
                    None => {
                        map.remove(&d.name);
                    }
                },
                _ => {
                    map.insert(d.name.clone(), Arc::new(d.value.clone()));
                }
            }
        }
    }
    if let Some(mut map) = custom {
        // Resolve var() inside custom properties so lookups are flat.
        let snapshot = map.clone();
        for v in map.values_mut() {
            if has_var(v) {
                match substitute(v, &snapshot, 0) {
                    Some(sub) => *v = Arc::new(sub),
                    None => *v = Arc::new(Vec::new()),
                }
            }
        }
        s.custom = Arc::new(map);
    }

    let initial = ComputedStyle::initial();
    let base_ctx = |font_size: f32| LengthContext {
        font_size,
        root_font_size: if is_root { 16.0 } else { root_font_size },
        viewport_width: ctx.media.width,
        viewport_height: ctx.media.height,
    };

    // Two passes: font properties first, so em units elsewhere see the final font-size.
    for pass in 0..2 {
        for (_, _, _, _, d) in &decls {
            if d.name.starts_with("--") {
                continue;
            }
            let font_prop = matches!(d.name.as_str(), "font-size" | "font");
            if (pass == 0) != font_prop {
                continue;
            }
            let value: std::borrow::Cow<[CV]> = if has_var(&d.value) {
                match substitute(&d.value, &s.custom, 0) {
                    Some(v) => std::borrow::Cow::Owned(v),
                    None => std::borrow::Cow::Owned(vec![CV::Token(Token::Ident("unset".into()))]),
                }
            } else {
                std::borrow::Cow::Borrowed(&d.value)
            };
            let lctx = base_ctx(s.font_size);
            let wide = keyword(&value).filter(|k| matches!(k.as_str(), "inherit" | "initial" | "unset" | "revert" | "revert-layer"));
            let longhands = expand(&d.name, &value, wide.as_deref());
            let items: Vec<(String, Vec<CV>)> = match longhands {
                Some(list) => list,
                None => vec![(d.name.clone(), value.into_owned())],
            };
            for (name, v) in items {
                if pass == 1 && name == "font-size" {
                    continue; // already applied in pass 0 via the `font` shorthand
                }
                match keyword(&v).as_deref() {
                    Some("inherit") => {
                        copy_longhand(&name, &mut s, parent);
                    }
                    Some("initial") => {
                        copy_longhand(&name, &mut s, &initial);
                    }
                    Some("unset" | "revert" | "revert-layer") => {
                        let src = if is_inherited(&name) { parent } else { &initial };
                        copy_longhand(&name, &mut s, src);
                    }
                    _ => {
                        let lctx = if name == "font-size" { lctx } else { base_ctx(s.font_size) };
                        apply(&name, &v, &mut s, parent, &lctx);
                    }
                }
            }
        }
    }

    // Computed-value fixups.
    if s.position == Position::Absolute || s.position == Position::Fixed {
        s.float = Float::None;
    }
    let parent_is_container = matches!(parent.display, Display::Flex | Display::InlineFlex | Display::Grid | Display::InlineGrid);
    if is_root || s.float != Float::None || matches!(s.position, Position::Absolute | Position::Fixed) || parent_is_container {
        s.display = s.display.blockify();
    }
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

fn is_background_keyword(k: &str) -> bool {
    matches!(
        k.to_ascii_lowercase().as_str(),
        "none" | "repeat" | "no-repeat" | "repeat-x" | "repeat-y" | "space" | "round" | "top" | "bottom" | "left"
            | "right" | "center" | "cover" | "contain" | "auto" | "fixed" | "scroll" | "local" | "border-box"
            | "padding-box" | "content-box" | "text"
    )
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
        let n = doc
            .descendants(Document::ROOT)
            .find(|&n| doc.element(n).is_some_and(|e| e.id.as_deref() == Some(id)))
            .unwrap();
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
        assert_eq!(a.background_image.as_deref(), Some("x.png"));
        assert_eq!(a.font_size, 12.0);
        assert_eq!(a.font_weight, 700);
        assert_eq!(a.font_style, FontStyle::Italic);
        assert_eq!(a.line_height, LineHeight::Number(1.5));
        assert_eq!(a.font_family.as_slice(), ["Helvetica Neue", "Arial", "sans-serif"]);
        assert_eq!((a.flex_grow, a.flex_shrink, a.flex_basis), (1.0, 1.0, LPA::Lp(LP::ZERO)));
        assert_eq!(a.text_decoration_line, DECORATION_UNDERLINE);
    }

    #[test]
    fn media_queries_and_blockification() {
        let doc = oxide_html::parse("<div id=f><span id=s>x</span></div><span id=fl>y</span>");
        let sheet = parse_stylesheet(
            "@media (max-width: 600px) { #f { display: none } } @media (min-width: 601px) { #f { display: flex } } #fl { float: left }",
        );
        let ctx = StyleContext { media: MediaContext { width: 1024.0, ..Default::default() } };
        let st = compute_styles(&doc, &[&sheet], &ctx);
        assert_eq!(by_id(&doc, &st, "f").display, Display::Flex);
        assert_eq!(by_id(&doc, &st, "s").display, Display::Block, "flex items are blockified");
        assert_eq!(by_id(&doc, &st, "fl").display, Display::Block, "floats are blockified");
        let narrow = StyleContext { media: MediaContext { width: 400.0, ..Default::default() } };
        let st = compute_styles(&doc, &[&sheet], &narrow);
        assert_eq!(by_id(&doc, &st, "f").display, Display::None);
    }

    #[test]
    fn invalid_background_shorthand_is_ignored() {
        let (d, s) = styles("<div id=a>x</div>", "#a { background: #f00 } #a { background: frobnicate(1) #00f }");
        assert_eq!(by_id(&d, &s, "a").background(), Rgba::rgb(0xff0000));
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
}
