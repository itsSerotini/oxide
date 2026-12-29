//! Computed values as text: what `getComputedStyle` returns for a property (CSSOM
//! "resolved value").

use std::fmt::Write as _;

use crate::container::ContainerType;
use crate::counters::{ListStyleType, Part};
use crate::easing::Easing;
use crate::grid::GridLine;
use crate::paint::ImageSource;
use crate::style::*;
use crate::values::{ColorValue, LengthPercentage as LP, LengthPercentageAuto as LPA, Rgba};

/// The element's box as last laid out: what percentages and `auto` came to.
#[derive(Debug, Clone, Copy, Default)]
pub struct Used {
    /// Border box size.
    pub size: Option<(f32, f32)>,
    /// The parent box's size, standing in for the containing block's.
    pub container: Option<(f32, f32)>,
}

/// Every longhand [`property`] answers for.
pub const PROPERTIES: &[&str] = &[
    "align-content",
    "align-items",
    "align-self",
    "animation-delay",
    "animation-direction",
    "animation-duration",
    "animation-fill-mode",
    "animation-iteration-count",
    "animation-name",
    "animation-play-state",
    "animation-timing-function",
    "aspect-ratio",
    "background-attachment",
    "background-clip",
    "background-color",
    "background-image",
    "background-origin",
    "background-position",
    "background-repeat",
    "background-size",
    "border-bottom-color",
    "border-bottom-left-radius",
    "border-bottom-right-radius",
    "border-bottom-style",
    "border-bottom-width",
    "border-collapse",
    "border-left-color",
    "border-left-style",
    "border-left-width",
    "border-right-color",
    "border-right-style",
    "border-right-width",
    "border-top-color",
    "border-top-left-radius",
    "border-top-right-radius",
    "border-top-style",
    "border-top-width",
    "bottom",
    "box-shadow",
    "box-sizing",
    "break-inside",
    "caption-side",
    "clear",
    "color",
    "color-scheme",
    "column-count",
    "column-fill",
    "column-gap",
    "column-rule-color",
    "column-rule-style",
    "column-rule-width",
    "column-span",
    "column-width",
    "container-name",
    "container-type",
    "content",
    "counter-increment",
    "counter-reset",
    "counter-set",
    "cursor",
    "display",
    "fill",
    "flex-basis",
    "flex-direction",
    "flex-grow",
    "flex-shrink",
    "flex-wrap",
    "float",
    "font-family",
    "font-size",
    "font-style",
    "font-weight",
    "grid-auto-flow",
    "grid-column-end",
    "grid-column-start",
    "grid-row-end",
    "grid-row-start",
    "height",
    "justify-content",
    "justify-items",
    "justify-self",
    "left",
    "letter-spacing",
    "line-height",
    "list-style-position",
    "list-style-type",
    "margin-bottom",
    "margin-left",
    "margin-right",
    "margin-top",
    "max-height",
    "max-width",
    "min-height",
    "min-width",
    "object-fit",
    "object-position",
    "opacity",
    "order",
    "outline-color",
    "outline-offset",
    "outline-style",
    "outline-width",
    "overflow-wrap",
    "overflow-x",
    "overflow-y",
    "padding-bottom",
    "padding-left",
    "padding-right",
    "padding-top",
    "pointer-events",
    "position",
    "right",
    "rotate",
    "row-gap",
    "scale",
    "scroll-behavior",
    "table-layout",
    "text-align",
    "text-decoration-color",
    "text-decoration-line",
    "text-indent",
    "text-overflow",
    "text-transform",
    "top",
    "transform",
    "transform-origin",
    "transition-delay",
    "transition-duration",
    "transition-property",
    "transition-timing-function",
    "translate",
    "user-select",
    "vertical-align",
    "visibility",
    "white-space",
    "width",
    "word-break",
    "word-spacing",
    "z-index",
    "-webkit-box-orient",
    "-webkit-line-clamp",
];

/// A number as CSS text, without the noise of `f32` arithmetic.
fn num(n: f32) -> String {
    let r = (n as f64 * 1e4).round() / 1e4;
    if r == 0.0 { "0".into() } else { format!("{r}") }
}

fn px(n: f32) -> String {
    format!("{}px", num(n))
}

fn lp(v: LP) -> String {
    match (v.px != 0.0, v.percent != 0.0) {
        (_, false) => px(v.px),
        (false, true) => format!("{}%", num(v.percent)),
        (true, true) => format!("calc({}% + {}px)", num(v.percent), num(v.px)),
    }
}

/// A length against `reference` where layout knows it.
fn used(v: LP, reference: Option<f32>) -> String {
    match reference {
        Some(r) => px(v.resolve(r)),
        None => lp(v),
    }
}

fn lpa(v: LPA) -> String {
    v.lp().map_or_else(|| v.to_string(), lp)
}

pub fn rgba(c: Rgba) -> String {
    if c.a == 255 {
        format!("rgb({}, {}, {})", c.r, c.g, c.b)
    } else {
        // The shortest alpha that reads back as the same byte.
        let a = c.a as f64 / 255.0;
        let short = (a * 100.0).round() / 100.0;
        let a = if (short * 255.0).round() as u8 == c.a { short } else { (a * 1000.0).round() / 1000.0 };
        format!("rgba({}, {}, {}, {a})", c.r, c.g, c.b)
    }
}

pub(crate) fn string(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}

fn image(i: &Option<ImageSource>) -> Option<String> {
    match i {
        None => Some("none".into()),
        Some(ImageSource::Url(u)) => Some(format!("url({})", string(u))),
        // Gradients are kept in a painted form that doesn't read back as CSS.
        Some(ImageSource::Gradient(_)) => None,
    }
}

fn seconds(list: &[f32]) -> String {
    list.iter().map(|s| format!("{}s", num(*s))).collect::<Vec<_>>().join(", ")
}

fn list<T>(list: &[T], one: impl Fn(&T) -> String) -> String {
    list.iter().map(one).collect::<Vec<_>>().join(", ")
}

fn layers<T>(list: &crate::paint::Layers<T>, one: impl Fn(&T) -> String) -> String {
    list.iter().map(one).collect::<Vec<_>>().join(", ")
}

fn names(list: &[String]) -> String {
    if list.is_empty() { "none".into() } else { list.join(", ") }
}

fn line(l: &GridLine) -> String {
    match l {
        GridLine::Auto => "auto".into(),
        GridLine::Line(n) => n.to_string(),
        GridLine::Span(n) => format!("span {n}"),
        GridLine::Name(n) => n.clone(),
        GridLine::Nth(i, n) => format!("{i} {n}"),
        GridLine::SpanTo(1, n) => format!("span {n}"),
        GridLine::SpanTo(i, n) => format!("span {i} {n}"),
    }
}

fn gap(v: Option<LP>) -> String {
    v.map_or_else(|| "normal".into(), lp)
}

/// The value of longhand `name` (lower case) or of a common shorthand or `--custom`
/// property. `None`: not one Oxide knows, or a value it can't write.
pub fn property(s: &ComputedStyle, name: &str, layout: &Used) -> Option<String> {
    if name.starts_with("--") {
        return s.custom.get(name).map(|v| crate::parser::to_css(v));
    }
    let color = |c: ColorValue| rgba(s.resolve_color(c));
    let all = |names: [&str; 4]| -> Option<String> {
        let v: Vec<String> = names.iter().map(|n| property(s, n, layout)).collect::<Option<_>>()?;
        Some(if v[1] != v[3] {
            v.join(" ")
        } else if v[0] != v[2] {
            v[..3].join(" ")
        } else if v[0] != v[1] {
            v[..2].join(" ")
        } else {
            v[0].clone()
        })
    };
    let two = |a: &str, b: &str| -> Option<String> {
        let (a, b) = (property(s, a, layout)?, property(s, b, layout)?);
        Some(if a == b { a } else { format!("{a} {b}") })
    };
    let cw = layout.container.map(|c| c.0);
    // Boxes have a used size; inline boxes and boxless elements don't.
    let boxed = !matches!(s.display, Display::None | Display::Contents | Display::Inline);
    let extent = |v: LPA, horizontal: bool| -> String {
        if let LPA::Lp(l) = v
            && l.percent == 0.0
        {
            return px(l.px);
        }
        let Some((w, h)) = layout.size.filter(|_| boxed) else { return lpa(v) };
        let border_box = if horizontal { w } else { h };
        if s.box_sizing == BoxSizing::BorderBox {
            return px(border_box);
        }
        let pad = |p: LP| p.resolve(cw.unwrap_or(0.0));
        let edges = if horizontal {
            s.border_width.left + s.border_width.right + pad(s.padding.left) + pad(s.padding.right)
        } else {
            s.border_width.top + s.border_width.bottom + pad(s.padding.top) + pad(s.padding.bottom)
        };
        px((border_box - edges).max(0.0))
    };
    let margin = |v: LPA| if boxed { v.lp().map_or_else(|| "0px".into(), |v| used(v, cw)) } else { lpa(v) };
    let padding = |v: LP| if boxed { used(v, cw) } else { lp(v) };
    let max = |v: Option<LP>| v.map_or_else(|| "none".into(), lp);
    let min = |v: LPA| if v.is_auto() && s.display != Display::None { "0px".into() } else { lpa(v) };
    Some(match name {
        "display" => s.display.as_str().into(),
        "position" => s.position.as_str().into(),
        "float" | "css-float" => s.float.as_str().into(),
        "clear" => s.clear.as_str().into(),
        "top" => lpa(s.inset.top),
        "right" => lpa(s.inset.right),
        "bottom" => lpa(s.inset.bottom),
        "left" => lpa(s.inset.left),
        "z-index" => s.z_index.map_or_else(|| "auto".into(), |z| z.to_string()),
        "box-sizing" => s.box_sizing.as_str().into(),
        "width" => extent(s.width, true),
        "height" => extent(s.height, false),
        "min-width" => min(s.min_width),
        "min-height" => min(s.min_height),
        "max-width" => {
            if s.max_width.is_auto() {
                "none".into()
            } else {
                lpa(s.max_width)
            }
        }
        "max-height" => max(s.max_height),
        "margin-top" => margin(s.margin.top),
        "margin-right" => margin(s.margin.right),
        "margin-bottom" => margin(s.margin.bottom),
        "margin-left" => margin(s.margin.left),
        "padding-top" => padding(s.padding.top),
        "padding-right" => padding(s.padding.right),
        "padding-bottom" => padding(s.padding.bottom),
        "padding-left" => padding(s.padding.left),
        "border-top-width" => px(s.border_width.top),
        "border-right-width" => px(s.border_width.right),
        "border-bottom-width" => px(s.border_width.bottom),
        "border-left-width" => px(s.border_width.left),
        "border-top-style" => s.border_style.top.as_str().into(),
        "border-right-style" => s.border_style.right.as_str().into(),
        "border-bottom-style" => s.border_style.bottom.as_str().into(),
        "border-left-style" => s.border_style.left.as_str().into(),
        "border-top-color" => color(s.border_color.top),
        "border-right-color" => color(s.border_color.right),
        "border-bottom-color" => color(s.border_color.bottom),
        "border-left-color" => color(s.border_color.left),
        "border-top-left-radius" => lp(s.border_radius[0]),
        "border-top-right-radius" => lp(s.border_radius[1]),
        "border-bottom-right-radius" => lp(s.border_radius[2]),
        "border-bottom-left-radius" => lp(s.border_radius[3]),
        "outline-width" => px(if s.outline_style == BorderStyle::None { 0.0 } else { s.outline_width }),
        "outline-style" => s.outline_style.as_str().into(),
        "outline-color" => color(s.outline_color),
        "outline-offset" => px(s.outline_offset),
        "cursor" => s.cursor.as_str().into(),
        "overflow-x" => s.overflow_x.as_str().into(),
        "overflow-y" => s.overflow_y.as_str().into(),
        "opacity" => num(s.opacity),
        "visibility" => s.visibility.as_str().into(),
        "pointer-events" => s.pointer_events.as_str().into(),
        "user-select" | "-webkit-user-select" => s.user_select.as_str().into(),
        "scroll-behavior" => if s.scroll_smooth { "smooth" } else { "auto" }.into(),
        "fill" => match s.fill {
            Fill::Initial => "rgb(0, 0, 0)".into(),
            Fill::None => "none".into(),
            Fill::Color(c) => color(c),
        },
        "color" => rgba(s.color),
        "background-color" => color(s.background_color),
        "background-image" => s.background_image.iter().map(image).collect::<Option<Vec<_>>>()?.join(", "),
        "background-size" => layers(&s.background_size, |b| match *b {
            BgSize::Auto => "auto".into(),
            BgSize::Cover => "cover".into(),
            BgSize::Contain => "contain".into(),
            BgSize::Explicit(w, LPA::Auto) => lpa(w),
            BgSize::Explicit(w, h) => format!("{} {}", lpa(w), lpa(h)),
        }),
        "background-position" => {
            // Always as percentages when zero, as browsers write the initial value.
            let one = |v: LP| if v.is_zero() { "0%".into() } else { lp(v) };
            layers(&s.background_position, |p| format!("{} {}", one(p.0), one(p.1)))
        }
        "background-repeat" => layers(&s.background_repeat, |r| match *r {
            (BgRepeat::Repeat, BgRepeat::No) => "repeat-x".into(),
            (BgRepeat::No, BgRepeat::Repeat) => "repeat-y".into(),
            (x, y) if x == y => x.as_str().into(),
            (x, y) => format!("{} {}", x.as_str(), y.as_str()),
        }),
        "background-origin" => layers(&s.background_origin, |b| b.as_str().into()),
        "background-clip" => layers(&s.background_clip, |b| b.as_str().into()),
        "background-attachment" => layers(&s.background_attachment, |a| a.as_str().into()),
        "object-fit" => s.object_fit.as_str().into(),
        "object-position" => format!("{} {}", lp(s.object_position.0), lp(s.object_position.1)),
        "container-type" => s.container_type.as_str().into(),
        "container-name" if s.container_name.is_empty() => "none".into(),
        "container-name" => s.container_name.join(" "),
        "container" => match (property(s, "container-name", layout)?, s.container_type) {
            (name, ContainerType::Normal) => name,
            (name, kind) => format!("{name} / {}", kind.as_str()),
        },
        "aspect-ratio" => {
            let ratio = s.aspect_ratio.ratio.map(|(w, h)| format!("{w} / {h}"));
            let auto = s.aspect_ratio.auto.then(|| "auto".to_owned());
            auto.into_iter().chain(ratio).collect::<Vec<_>>().join(" ")
        }
        "color-scheme" => s.color_scheme.to_css(),
        "box-shadow" => {
            if s.box_shadow.is_empty() {
                return Some("none".into());
            }
            let one = |b: &crate::paint::Shadow| {
                let mut t = format!("{} {} {} {} {}", color(b.color), px(b.x), px(b.y), px(b.blur), px(b.spread));
                if b.inset {
                    t.push_str(" inset");
                }
                t
            };
            s.box_shadow.iter().map(one).collect::<Vec<_>>().join(", ")
        }
        "transform" => match &s.transform {
            None => "none".into(),
            Some(t) => {
                let m = t.whole().resolve(layout.size.unwrap_or_default());
                format!("matrix({})", [m.a, m.b, m.c, m.d, m.e, m.f].map(num).join(", "))
            }
        },
        "rotate" => s.rotate.map_or_else(|| "none".into(), |a| format!("{}deg", num(a))),
        "translate" => match s.translate {
            None => "none".into(),
            Some((x, y)) if y == LP::ZERO => lp(x),
            Some((x, y)) => format!("{} {}", lp(x), lp(y)),
        },
        "scale" => match s.scale {
            None => "none".into(),
            Some((x, y)) if x == y => num(x),
            Some((x, y)) => format!("{} {}", num(x), num(y)),
        },
        "transform-origin" => {
            let (w, h) = (layout.size.map(|s| s.0), layout.size.map(|s| s.1));
            format!("{} {}", used(s.transform_origin.0, w), used(s.transform_origin.1, h))
        }
        "transition-property" => names(&s.motion.transition_property),
        "transition-duration" => seconds(&s.motion.transition_duration),
        "transition-delay" => seconds(&s.motion.transition_delay),
        "transition-timing-function" => list(&s.motion.transition_easing, Easing::to_css),
        "animation-timing-function" => list(&s.motion.animation_easing, Easing::to_css),
        "animation-direction" => list(&s.motion.animation_direction, |d| d.as_str().into()),
        "animation-fill-mode" => list(&s.motion.animation_fill, |f| f.as_str().into()),
        "animation-play-state" => list(&s.motion.animation_play, |p| p.as_str().into()),
        "animation-name" => names(&s.motion.animation_name),
        "animation-duration" => seconds(&s.motion.animation_duration),
        "animation-delay" => seconds(&s.motion.animation_delay),
        "animation-iteration-count" => {
            let one = |n: &f32| if n.is_infinite() { "infinite".into() } else { num(*n) };
            s.motion.animation_iteration_count.iter().map(one).collect::<Vec<_>>().join(", ")
        }
        "font-family" => {
            let one = |f: &String| if f.contains(|c: char| !(c.is_alphanumeric() || c == '-' || c == '_')) { string(f) } else { f.clone() };
            s.font_family.iter().map(one).collect::<Vec<_>>().join(", ")
        }
        "font-size" => px(s.font_size),
        "font-weight" => s.font_weight.to_string(),
        "font-style" => s.font_style.as_str().into(),
        "line-height" => match s.line_height {
            LineHeight::Normal => "normal".into(),
            l => px(l.resolve(s.font_size)),
        },
        "text-align" => s.text_align.as_str().into(),
        "text-decoration-line" | "text-decoration" => {
            let mut t = String::new();
            for (bit, name) in
                [(DECORATION_UNDERLINE, "underline"), (DECORATION_OVERLINE, "overline"), (DECORATION_LINE_THROUGH, "line-through")]
            {
                if s.text_decoration_line & bit != 0 {
                    let _ = write!(t, "{}{name}", if t.is_empty() { "" } else { " " });
                }
            }
            if t.is_empty() { "none".into() } else { t }
        }
        "text-decoration-color" => color(s.text_decoration_color),
        "text-transform" => s.text_transform.as_str().into(),
        "text-indent" => lp(s.text_indent),
        "white-space" => s.white_space.as_str().into(),
        "overflow-wrap" | "word-wrap" => if s.overflow_wrap { "break-word" } else { "normal" }.into(),
        "word-break" => if s.word_break_all { "break-all" } else { "normal" }.into(),
        "letter-spacing" => {
            if s.letter_spacing == 0.0 {
                "normal".into()
            } else {
                px(s.letter_spacing)
            }
        }
        "word-spacing" => px(s.word_spacing),
        "vertical-align" => s.vertical_align.as_str().into(),
        "list-style-type" => s.list_style_type.to_css(),
        "counter-reset" => crate::counters::changes_text(&s.counter_reset),
        "counter-increment" => crate::counters::changes_text(&s.counter_increment),
        "counter-set" => crate::counters::changes_text(&s.counter_set),
        "list-style-position" => s.list_style_position.as_str().into(),
        "table-layout" => if s.table_layout_fixed { "fixed" } else { "auto" }.into(),
        "caption-side" => if s.caption_bottom { "bottom" } else { "top" }.into(),
        "border-collapse" => if s.border_collapse { "collapse" } else { "separate" }.into(),
        "flex-direction" => s.flex_direction.as_str().into(),
        "flex-wrap" => s.flex_wrap.as_str().into(),
        "flex-grow" => num(s.flex_grow),
        "flex-shrink" => num(s.flex_shrink),
        "flex-basis" => lpa(s.flex_basis),
        "flex" => format!("{} {} {}", num(s.flex_grow), num(s.flex_shrink), lpa(s.flex_basis)),
        "order" => s.order.to_string(),
        "text-overflow" => if s.text_ellipsis { "ellipsis" } else { "clip" }.into(),
        "-webkit-line-clamp" => s.line_clamp.map_or("none".into(), |n| n.to_string()),
        "-webkit-box-orient" => if s.legacy_box_vertical { "vertical" } else { "horizontal" }.into(),
        "justify-content" => s.justify_content.as_str().into(),
        "align-items" => s.align_items.as_str().into(),
        "align-self" => s.align_self.as_str().into(),
        "align-content" => s.align_content.as_str().into(),
        "justify-items" => s.justify_items.as_str().into(),
        "justify-self" => s.justify_self.as_str().into(),
        "grid-auto-flow" => match (s.grid_auto_flow.column, s.grid_auto_flow.dense) {
            (false, false) => "row",
            (true, false) => "column",
            (false, true) => "row dense",
            (true, true) => "column dense",
        }
        .into(),
        "grid-row-start" => line(&s.grid_row_start),
        "grid-row-end" => line(&s.grid_row_end),
        "grid-column-start" => line(&s.grid_column_start),
        "grid-column-end" => line(&s.grid_column_end),
        "row-gap" => gap(s.row_gap),
        "column-gap" => gap(s.column_gap),
        "column-count" => s.column_count.map_or_else(|| "auto".into(), |n| n.to_string()),
        "column-width" => s.column_width.map_or_else(|| "auto".into(), px),
        "column-fill" => if s.column_fill_auto { "auto" } else { "balance" }.into(),
        "column-span" => if s.column_span_all { "all" } else { "none" }.into(),
        "column-rule-width" => px(if s.column_rule_style == BorderStyle::None { 0.0 } else { s.column_rule_width }),
        "column-rule-style" => s.column_rule_style.as_str().into(),
        "column-rule-color" => color(s.column_rule_color),
        "break-inside" => if s.break_inside_avoid { "avoid" } else { "auto" }.into(),
        "content" => match &s.content {
            None => "normal".into(),
            Some(c) => {
                let style = |s: &ListStyleType| if *s == ListStyleType::Decimal { String::new() } else { format!(", {}", s.to_css()) };
                let one = |p: &Part| match p {
                    Part::Text(t) => string(t),
                    Part::Counter { name, join: None, style: s } => format!("counter({name}{})", style(s)),
                    Part::Counter { name, join: Some(join), style: s } => format!("counters({name}, {}{})", string(join), style(s)),
                };
                if c.is_empty() { "\"\"".into() } else { c.iter().map(one).collect::<Vec<_>>().join(" ") }
            }
        },
        "margin" => all(["margin-top", "margin-right", "margin-bottom", "margin-left"])?,
        "padding" => all(["padding-top", "padding-right", "padding-bottom", "padding-left"])?,
        "inset" => all(["top", "right", "bottom", "left"])?,
        "border-width" => all(["border-top-width", "border-right-width", "border-bottom-width", "border-left-width"])?,
        "border-style" => all(["border-top-style", "border-right-style", "border-bottom-style", "border-left-style"])?,
        "border-color" => all(["border-top-color", "border-right-color", "border-bottom-color", "border-left-color"])?,
        "border-radius" => {
            all(["border-top-left-radius", "border-top-right-radius", "border-bottom-right-radius", "border-bottom-left-radius"])?
        }
        "border-top" | "border-right" | "border-bottom" | "border-left" => {
            let part = |p: &str| property(s, &format!("{name}-{p}"), layout);
            format!("{} {} {}", part("width")?, part("style")?, part("color")?)
        }
        "border" => {
            let side = property(s, "border-top", layout)?;
            let same = ["border-right", "border-bottom", "border-left"].iter().all(|n| property(s, n, layout).as_ref() == Some(&side));
            if same { side } else { String::new() }
        }
        "overflow" => two("overflow-x", "overflow-y")?,
        "gap" => two("row-gap", "column-gap")?,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn style(css: &str) -> ComputedStyle {
        let doc = oxide_html::parse(&format!("<!doctype html><p style=\"{css}\">x"));
        let s = compute_styles(&doc, &[], &StyleContext::default());
        s.get(doc.find_element("p").unwrap()).unwrap().clone()
    }

    #[test]
    fn every_listed_property_has_a_value() {
        let s = ComputedStyle::initial();
        for p in PROPERTIES {
            assert!(property(&s, p, &Used::default()).is_some(), "{p}");
        }
        assert_eq!(property(&s, "nonsense", &Used::default()), None);
    }

    #[test]
    fn values_read_as_browsers_write_them() {
        let s = style(
            "color: #0008; margin: 1px 2px; width: 50%; padding: 10%; font-family: 'A B', serif; transform: translate(10%, 5px); translate: -50% 1px; scale: 2; overflow: hidden auto; line-height: 1.5; border: 2px solid red; --a: b c",
        );
        let layout = Used { size: Some((104.0, 60.0)), container: Some((200.0, 100.0)) };
        for (name, want) in [
            ("color", "rgba(0, 0, 0, 0.533)"),
            ("margin", "1px 2px"),
            ("width", "60px"),
            ("padding-left", "20px"),
            ("font-family", "\"A B\", serif"),
            ("transform", "matrix(1, 0, 0, 1, 10.4, 5)"),
            ("translate", "-50% 1px"),
            ("scale", "2"),
            ("overflow", "hidden auto"),
            ("line-height", "24px"),
            ("border", "2px solid rgb(255, 0, 0)"),
            ("display", "block"),
            ("--a", "b c"),
        ] {
            assert_eq!(property(&s, name, &layout).as_deref(), Some(want), "{name}");
        }
        assert_eq!(property(&s, "width", &Used::default()).as_deref(), Some("50%"));
    }
}
