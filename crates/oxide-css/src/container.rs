//! Container queries (CSS Conditional Rules 5): `@container`, and the units `cqw`, `cqh`…
//!
//! The size of a container is known only once the page is laid out, and the layout needs the
//! styles. So the two take turns: styles are made with the sizes known so far ([`Sizes`]; at
//! first none, and a condition on an unknown size isn't met), the page is laid out, and if a
//! container has a size that some condition answers otherwise, what is in it is styled again
//! ([`Restyler::settle`](crate::Restyler::settle)). It ends because a container's size never
//! depends on what is in it (size containment, which `container-type` brings): after the
//! first turn the outermost containers have theirs, after the next those in them.
//!
//! What an element's children can query goes down the tree with inheritance: each style has a
//! link to the containers around the children ([`Container`]). So an element is styled again
//! if, and only if, one of those is another than it was.

use std::collections::HashMap;
use std::sync::Arc;

use oxide_html::NodeId;

use crate::media::{MediaContext, Part, compare, split_range};
use crate::parser::ComponentValue as CV;
use crate::style::CustomProperties;
use crate::tokenizer::Token;
use crate::values::{LengthContext, keyword, length_px, significant};

/// `container-type`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ContainerType {
    /// Only its style can be asked about.
    #[default]
    Normal,
    InlineSize,
    Size,
}

impl ContainerType {
    pub fn parse(v: &[CV]) -> Option<Self> {
        Some(match keyword(v)?.as_str() {
            "normal" => Self::Normal,
            "inline-size" => Self::InlineSize,
            "size" => Self::Size,
            _ => return None,
        })
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Normal => "normal",
            Self::InlineSize => "inline-size",
            Self::Size => "size",
        }
    }
}

/// `container-name`: none, or some names.
pub fn parse_names(v: &[CV]) -> Option<Arc<[String]>> {
    let names: Vec<String> = significant(v).map(|c| c.ident().map(str::to_string)).collect::<Option<_>>()?;
    let reserved = |n: &String| {
        ["none", "and", "or", "not", "default", "inherit", "initial", "unset", "revert", "revert-layer"]
            .iter()
            .any(|r| n.eq_ignore_ascii_case(r))
    };
    match &names[..] {
        [n] if n.eq_ignore_ascii_case("none") => Some(Arc::from([])),
        [] => None,
        _ if names.iter().any(reserved) => None,
        _ => Some(names.into()),
    }
}

/// The content box of each container, as far as they are known. Of a size that no condition
/// tells from the one before, the one before is kept.
pub type Sizes = HashMap<NodeId, (f32, f32)>;

/// An element that what is in it can ask about, and the one around that.
#[derive(Debug)]
pub struct Container {
    pub node: NodeId,
    pub kind: ContainerType,
    pub names: Arc<[String]>,
    /// Of its content box, once that is known.
    pub size: Option<(f32, f32)>,
    pub font_size: f32,
    pub custom: Arc<CustomProperties>,
    pub outer: Option<Arc<Container>>,
}

impl PartialEq for Container {
    fn eq(&self, o: &Self) -> bool {
        let (mut a, mut b) = (self, o);
        // (Not by recursion: there can be as many as the tree is deep.)
        loop {
            let same = a.node == b.node && a.kind == b.kind && a.names == b.names && a.size == b.size && a.font_size == b.font_size;
            if !same || a.custom != b.custom {
                return false;
            }
            match (&a.outer, &b.outer) {
                (None, None) => return true,
                (Some(x), Some(y)) if Arc::ptr_eq(x, y) => return true,
                (Some(x), Some(y)) => (a, b) = (x, y),
                _ => return false,
            }
        }
    }
}

impl Drop for Container {
    fn drop(&mut self) {
        // (Nor is this.)
        let mut next = self.outer.take();
        while let Some(mut c) = next.and_then(Arc::into_inner) {
            next = c.outer.take();
        }
    }
}

impl Container {
    fn width(&self) -> Option<f32> {
        self.size.map(|s| s.0).filter(|_| self.kind != ContainerType::Normal)
    }

    fn height(&self) -> Option<f32> {
        self.size.map(|s| s.1).filter(|_| self.kind == ContainerType::Size)
    }

    /// Itself and those around it, from the inside out.
    fn chain(this: &Option<Arc<Container>>) -> impl Iterator<Item = &Container> {
        std::iter::successors(this.as_deref(), |c| c.outer.as_deref())
    }

    /// What 100cqw and 100cqh are in it: the small viewport's where no container says.
    pub fn units(this: &Option<Arc<Container>>, viewport: (f32, f32)) -> (f32, f32) {
        if this.is_none() {
            return viewport;
        }
        let w = Self::chain(this).find(|c| c.kind != ContainerType::Normal).and_then(Container::width);
        let h = Self::chain(this).find(|c| c.kind == ContainerType::Size).and_then(Container::height);
        (w.unwrap_or(viewport.0), h.unwrap_or(viewport.1))
    }
}

/// What the conditions of an element are looked up in.
pub struct Around<'a> {
    /// The containers around it.
    pub containers: &'a Option<Arc<Container>>,
    /// The custom properties of its parent, which any element answers for.
    pub custom: &'a CustomProperties,
    pub root_font_size: f32,
    pub media: &'a MediaContext,
}

/// The conditions of an `@container` rule: one of them has to be met.
#[derive(Debug, Clone, PartialEq)]
pub struct ContainerQuery(Vec<Condition>);

#[derive(Debug, Clone, PartialEq)]
struct Condition {
    name: Option<String>,
    /// Empty: that there is a container with that name.
    test: Vec<CV>,
    /// Which sizes it asks for.
    width: bool,
    height: bool,
    style: bool,
}

/// Groups in groups looked into.
const MAX_DEPTH: usize = 32;

/// Three-valued: `None` is "unknown", which `not` leaves as it is.
type Answer = Option<bool>;

impl ContainerQuery {
    /// `None`: not a condition, and the rule is dropped.
    pub fn parse(prelude: &[CV]) -> Option<Self> {
        prelude.split(|c| matches!(c, CV::Token(Token::Comma))).map(Condition::parse).collect::<Option<Vec<_>>>().map(Self)
    }

    /// Whether it holds for what is in these containers.
    pub fn matches(&self, around: &Around) -> bool {
        self.0.iter().any(|c| c.matches(around))
    }

    /// Whether it gives what is in `c` another answer when `c` is as large as `size`.
    fn tells(&self, c: &Arc<Container>, size: (f32, f32), around: &Around) -> bool {
        self.0.iter().filter(|q| q.fits(c)).any(|q| q.answer(c, c.size, around) != q.answer(c, Some(size), around))
    }
}

/// The size to remember for a container whose content box is now `size`: `None` if what is
/// known of it does. `units`: something in the page is as large as a share of one.
pub fn settled<'q>(
    c: &Arc<Container>,
    size: (f32, f32),
    mut queries: impl Iterator<Item = &'q ContainerQuery>,
    units: bool,
    around: &Around,
) -> Option<(f32, f32)> {
    // (Far less than a pixel is a matter of rounding.)
    let same = |a: f32, b: f32| (a - b).abs() < 0.01;
    let known = c.size.is_some_and(|s| same(s.0, size.0) && (c.kind != ContainerType::Size || same(s.1, size.1)));
    if c.kind == ContainerType::Normal || known {
        return None;
    }
    (units || queries.any(|q| q.tells(c, size, around))).then_some(size)
}

impl Condition {
    fn parse(c: &[CV]) -> Option<Self> {
        let words: Vec<&CV> = significant(c).collect();
        let name = words.first()?.ident().filter(|n| !n.eq_ignore_ascii_case("not"));
        if let Some(n) = name {
            parse_names(&[CV::Token(Token::Ident(n.to_string()))]).filter(|l| !l.is_empty())?;
        }
        let test: Vec<CV> = words.iter().skip(usize::from(name.is_some())).map(|c| (*c).clone()).collect();
        let mut out = Condition { name: name.map(str::to_string), test, width: false, height: false, style: false };
        if !out.test.is_empty() {
            out.look(&out.test.clone(), 0)?;
        }
        Some(out)
    }

    /// Finds out what is asked for. `None`: it can't be read.
    fn look(&mut self, c: &[CV], depth: usize) -> Option<()> {
        crate::supports::boolean(c, &mut |c| {
            match c {
                CV::Block { open: '(', contents } => {
                    // Something in parentheses that is neither is allowed, and unknown.
                    let mut inner = self.clone();
                    if depth < MAX_DEPTH && inner.look(contents, depth + 1).is_some() {
                        *self = inner;
                    } else if let Some(name) = size_feature(contents) {
                        self.width |= !matches!(name, "height" | "block-size");
                        self.height |= !matches!(name, "width" | "inline-size");
                    }
                }
                CV::Function { name, .. } => self.style |= name.eq_ignore_ascii_case("style"),
                _ => return None,
            }
            Some(true)
        })
        .map(|_| ())
    }

    /// Whether `c` is one it can be about.
    fn fits(&self, c: &Container) -> bool {
        self.name.as_ref().is_none_or(|n| c.names.contains(n))
            && match c.kind {
                ContainerType::Size => true,
                ContainerType::InlineSize => !self.height,
                ContainerType::Normal => !self.width && !self.height,
            }
    }

    fn matches(&self, around: &Around) -> bool {
        // Any element has a style, so the nearest is the parent.
        if self.name.is_none() && self.style && !self.width && !self.height {
            return evaluate(&self.test, &mut |f| ask(f, None, around.custom, around)).unwrap_or(false);
        }
        Container::chain(around.containers).find(|c| self.fits(c)).is_some_and(|c| self.answer(c, c.size, around))
    }

    fn answer(&self, c: &Container, size: Option<(f32, f32)>, around: &Around) -> bool {
        if self.test.is_empty() {
            return true;
        }
        let viewport = (around.media.width, around.media.height);
        let (container_width, container_height) = Container::units(&c.outer, viewport);
        let lengths =
            LengthContext { container_width, container_height, ..LengthContext::new(c.font_size, around.root_font_size, viewport) };
        let asked = size.map(|s| (s, lengths));
        evaluate(&self.test, &mut |f| ask(f, asked, &c.custom, around)).unwrap_or(false)
    }
}

/// `not`, `and` and `or` of what `each` says of functions and what is in parentheses.
fn evaluate(c: &[CV], each: &mut dyn FnMut(&CV) -> Answer) -> Answer {
    let words: Vec<&CV> = significant(c).collect();
    let word = |c: &CV, w: &str| c.ident().is_some_and(|i| i.eq_ignore_ascii_case(w));
    if words.first().is_some_and(|c| word(c, "not")) {
        return evaluate(&[(*words.get(1)?).clone()], each).map(|x| !x);
    }
    let one = |c: &CV, each: &mut dyn FnMut(&CV) -> Answer| match c {
        CV::Block { open: '(', contents } if is_condition(contents) => evaluate(contents, each),
        c => each(c),
    };
    let mut met = one(words.first()?, each);
    for pair in words[1..].chunks(2) {
        let [op, x] = pair else { return None };
        let x = one(x, each);
        met = if word(op, "and") {
            match (met, x) {
                (Some(false), _) | (_, Some(false)) => Some(false),
                (Some(true), Some(true)) => Some(true),
                _ => None,
            }
        } else {
            match (met, x) {
                (Some(true), _) | (_, Some(true)) => Some(true),
                (Some(false), Some(false)) => Some(false),
                _ => None,
            }
        };
    }
    met
}

/// Whether what is in parentheses is a condition of its own.
fn is_condition(contents: &[CV]) -> bool {
    match significant(contents).next() {
        Some(CV::Block { open: '(', .. }) => true,
        // (`calc(…) < width` is none.)
        Some(CV::Function { name, .. }) => name.eq_ignore_ascii_case("style"),
        Some(c) => c.ident().is_some_and(|i| i.eq_ignore_ascii_case("not")),
        None => false,
    }
}

/// The size a feature is about.
fn size_feature(f: &[CV]) -> Option<&'static str> {
    significant(f).filter_map(CV::ident).find_map(|i| {
        let i = i.to_ascii_lowercase();
        let base = i.strip_prefix("min-").or(i.strip_prefix("max-")).unwrap_or(&i);
        ["width", "height", "inline-size", "block-size", "aspect-ratio", "orientation"].into_iter().find(|n| *n == base)
    })
}

/// One question: about a size, in parentheses, or `style(…)`.
fn ask(f: &CV, size: Option<((f32, f32), LengthContext)>, custom: &CustomProperties, around: &Around) -> Answer {
    match f {
        CV::Block { open: '(', contents } => {
            let words: Vec<CV> = significant(contents).cloned().collect();
            size_feature(&words)?;
            // (Not known yet: no answer, whichever way it is asked.)
            let (size, lengths) = size?;
            about_size(&words, size, &lengths)
        }
        CV::Function { name, args } if name.eq_ignore_ascii_case("style") => {
            if is_condition(args) {
                return evaluate(args, &mut |f| match f {
                    CV::Block { open: '(', contents } => about_style(contents, custom, around),
                    _ => None,
                });
            }
            about_style(args, custom, around)
        }
        _ => None,
    }
}

fn about_size(f: &[CV], (w, h): (f32, f32), lengths: &LengthContext) -> Answer {
    let actual = |name: &str| match name {
        "width" | "inline-size" => Some(w),
        "height" | "block-size" => Some(h),
        "aspect-ratio" => Some(w / h.max(f32::EPSILON)),
        _ => None,
    };
    let value = |c: &CV| match c {
        CV::Token(Token::Number(n)) => Some(*n),
        c => length_px(c, lengths),
    };
    match f {
        [CV::Token(Token::Ident(name))] if name.eq_ignore_ascii_case("orientation") => Some(true),
        [CV::Token(Token::Ident(name))] => actual(&name.to_ascii_lowercase()).map(|v| v != 0.0),
        [CV::Token(Token::Ident(name)), CV::Token(Token::Colon), rest @ ..] => {
            let name = name.to_ascii_lowercase();
            if name == "orientation" {
                return match keyword(rest)?.as_str() {
                    "landscape" => Some(w > h),
                    "portrait" => Some(h >= w),
                    _ => None,
                };
            }
            let (base, op) = match (name.strip_prefix("min-"), name.strip_prefix("max-")) {
                (Some(b), _) => (b, ">="),
                (_, Some(b)) => (b, "<="),
                _ => (name.as_str(), "="),
            };
            let v = match split_range(rest, &value)[..] {
                [Part::Value(v)] => v,
                _ => return None,
            };
            Some(compare(actual(base)?, op, v))
        }
        _ => match &split_range(f, &value)[..] {
            [Part::Name(n), Part::Op(op), Part::Value(v)] => Some(compare(actual(n)?, op, *v)),
            [Part::Value(v), Part::Op(op), Part::Name(n)] => Some(compare(*v, op, actual(n)?)),
            [Part::Value(lo), Part::Op(a), Part::Name(n), Part::Op(b), Part::Value(hi)] => {
                let x = actual(n)?;
                Some(compare(*lo, a, x) && compare(x, b, *hi))
            }
            _ => None,
        },
    }
}

/// `--name`, or `--name: value`.
fn about_style(f: &[CV], custom: &CustomProperties, around: &Around) -> Answer {
    let mut words = f.iter().skip_while(|c| c.is_ws());
    let name = words.next()?.ident().filter(|n| n.starts_with("--"))?;
    let has = custom.get(name);
    let mut words = words.skip_while(|c| c.is_ws());
    match words.next() {
        None => return Some(has.is_some()),
        Some(CV::Token(Token::Colon)) => {}
        Some(_) => return None,
    }
    let value: Vec<CV> = words.cloned().collect();
    let of = match keyword(&value).as_deref() {
        Some("initial") => return Some(has.is_none()),
        Some("inherit" | "unset" | "revert" | "revert-layer") => {
            // As the element around that one has it, which isn't known here.
            let _ = around;
            return None;
        }
        _ => crate::style::substituted(&value, custom),
    };
    let words = |v: &[CV]| significant(v).cloned().collect::<Vec<_>>();
    Some(has.zip(of).is_some_and(|(a, b)| words(a) == words(&b)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser::parse_values;

    fn container(kind: ContainerType, names: &str, size: (f32, f32), outer: Option<Arc<Container>>) -> Option<Arc<Container>> {
        let names = parse_names(&parse_values(names)).unwrap();
        let custom = Arc::default();
        Some(Arc::new(Container { node: NodeId(1), kind, names, size: Some(size), font_size: 10.0, custom, outer }))
    }

    fn holds(q: &str, containers: &Option<Arc<Container>>) -> Option<bool> {
        let media = MediaContext::default();
        let custom = CustomProperties::default();
        let around = Around { containers, custom: &custom, root_font_size: 16.0, media: &media };
        ContainerQuery::parse(&parse_values(q)).map(|q| q.matches(&around))
    }

    #[test]
    fn conditions_ask_the_nearest_container_that_can_answer() {
        let card = container(ContainerType::Size, "card box", (800.0, 100.0), None);
        let inner = container(ContainerType::InlineSize, "side", (300.0, 50.0), card);
        for (q, want) in [
            ("(width: 300px)", true),
            ("(min-width: 30em)", true),
            ("(min-width: 31em)", false),
            ("(width >= 200px) and (max-width: 400px)", true),
            ("(200px < width <= 300px)", true),
            ("not (width > 300px)", true),
            ("(inline-size = calc(100px * 3))", true),
            // Only the outer one answers for its height.
            ("(height = 100px)", true),
            ("(width = 800px) and (height = 100px)", true),
            ("(aspect-ratio: 8/1)", true),
            ("(orientation: landscape)", true),
            ("(orientation)", true),
            ("card (width: 800px)", true),
            ("side (width: 800px)", false),
            ("side (height: 50px)", false),
            ("other (width)", false),
            ("card", true),
            ("Card", false),
            ("other", false),
            ("other (width), card (width: 800px)", true),
            // A share of the container around the one that is asked.
            ("(width < 50cqw)", true),
            // What isn't known is neither so nor not so.
            ("(colour: red)", false),
            ("not (colour: red)", false),
            ("(colour: red) or (width: 300px)", true),
            ("not ((colour: red) and (width: 1px))", true),
            ("scroll-state(stuck: top)", false),
            ("(width: red)", false),
        ] {
            assert_eq!(holds(q, &inner), Some(want), "{q}");
        }
        for q in ["", "width > 1px", "none (width)", "(width) and (height) or (width)", "a b (width)", "(width),"] {
            assert_eq!(holds(q, &inner), None, "{q}");
        }
        assert_eq!(holds("(width > 0px)", &None), Some(false));
        assert_eq!(holds(&format!("{}width{}", "(".repeat(5000), ")".repeat(5000)), &inner), Some(false));
    }

    #[test]
    fn styles_are_asked_of_any_element() {
        let media = MediaContext::default();
        let mut custom = CustomProperties::default();
        custom.set_for_test("--theme", "dark");
        custom.set_for_test("--other", "dark");
        let around = Around { containers: &None, custom: &custom, root_font_size: 16.0, media: &media };
        for (q, want) in [
            ("style(--theme: dark)", true),
            ("style(--theme:dark )", true),
            ("style(--theme: light)", false),
            ("not style(--theme: light)", true),
            ("style(--theme)", true),
            ("style(--none)", false),
            ("style(--none: initial)", true),
            ("style(--theme: var(--other))", true),
            ("style((--theme: dark) and (not (--other: light)))", true),
            ("style(color: red)", false),
            ("style(--theme: dark) and (width > 1px)", false),
        ] {
            assert_eq!(ContainerQuery::parse(&parse_values(q)).map(|q| q.matches(&around)), Some(want), "{q}");
        }
    }

    #[test]
    fn only_a_size_that_makes_a_difference_is_remembered() {
        let c = container(ContainerType::InlineSize, "none", (300.0, 50.0), None).unwrap();
        let q = ContainerQuery::parse(&parse_values("(min-width: 400px)")).unwrap();
        let (media, custom) = (MediaContext::default(), CustomProperties::default());
        let around = Around { containers: &None, custom: &custom, root_font_size: 16.0, media: &media };
        let settle = |size, units| settled(&c, size, [&q].into_iter(), units, &around);
        assert_eq!(settle((399.0, 1.0), false), None);
        assert_eq!(settle((400.0, 1.0), false), Some((400.0, 1.0)));
        assert_eq!(settle((301.0, 1.0), true), Some((301.0, 1.0)));
        assert_eq!(settle((300.0, 1.0), true), None, "its height says nothing");
    }
}
