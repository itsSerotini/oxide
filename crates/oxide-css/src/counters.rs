//! CSS counters: what `content` and list markers write, `counter-reset` and its like, and
//! `@counter-style` (CSS Lists 3 and CSS Counter Styles 3).
//!
//! What the counters are where is found out by layout, which goes through the document.

use std::collections::HashMap;
use std::sync::Arc;

use crate::parser::{ComponentValue as CV, Declaration};
use crate::tokenizer::Token;
use crate::values::significant;

/// Characters a number may take: past that it is written in digits.
const MAX_LENGTH: usize = 200;

/// `list-style-type`, and how `counter()` writes a number.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum ListStyleType {
    None,
    #[default]
    Disc,
    Circle,
    Square,
    DisclosureOpen,
    DisclosureClosed,
    Decimal,
    /// One of the other predefined ones, or a `@counter-style`.
    Named(Arc<str>),
    /// This text whatever the number.
    Text(Arc<str>),
}

impl ListStyleType {
    /// (Every other word is the name of a style there may be.)
    pub fn word(word: &str) -> Option<Self> {
        let lower = word.to_ascii_lowercase();
        Some(match lower.as_str() {
            "none" => Self::None,
            "disc" => Self::Disc,
            "circle" => Self::Circle,
            "square" => Self::Square,
            "disclosure-open" => Self::DisclosureOpen,
            "disclosure-closed" => Self::DisclosureClosed,
            "decimal" => Self::Decimal,
            "inherit" | "initial" | "unset" | "revert" | "revert-layer" | "default" => return None,
            _ => Self::Named(folded(word).into()),
        })
    }

    pub fn parse(c: &CV) -> Option<Self> {
        match c {
            CV::Token(Token::String(s)) => Some(Self::Text(s.as_str().into())),
            c => Self::word(c.ident()?),
        }
    }

    /// Whether what it writes depends on the number.
    pub fn counts(&self) -> bool {
        matches!(self, Self::Decimal | Self::Named(_))
    }

    pub fn to_css(&self) -> String {
        match self {
            Self::None => "none".into(),
            Self::Disc => "disc".into(),
            Self::Circle => "circle".into(),
            Self::Square => "square".into(),
            Self::DisclosureOpen => "disclosure-open".into(),
            Self::DisclosureClosed => "disclosure-closed".into(),
            Self::Decimal => "decimal".into(),
            Self::Named(n) => n.to_string(),
            Self::Text(t) => crate::serialize::string(t),
        }
    }
}

/// A piece of `content`.
#[derive(Debug, Clone, PartialEq)]
pub enum Part {
    Text(Arc<str>),
    /// `url(…)`.
    Image(Arc<str>),
    /// `counter(name, style)`; with `join`, `counters(name, join, style)`.
    Counter {
        name: Arc<str>,
        join: Option<Arc<str>>,
        style: ListStyleType,
    },
}

/// `counter(…)` or `counters(…)`.
pub fn counter(name: &str, args: &[CV]) -> Option<Part> {
    let mut args = args.split(|c| matches!(c, CV::Token(Token::Comma))).map(|a| significant(a).collect::<Vec<_>>());
    let mut one = || match args.next().as_deref() {
        Some([c]) => Some(Some((*c).clone())),
        Some(_) => None,
        None => Some(None),
    };
    let of = one()??;
    let join = if name.eq_ignore_ascii_case("counters") {
        let CV::Token(Token::String(s)) = one()?? else { return None };
        Some(Arc::from(s.as_str()))
    } else {
        None
    };
    let style = one()?.map_or(Some(ListStyleType::Decimal), |c| ListStyleType::word(c.ident()?))?;
    let name = counter_name(of.ident()?)?;
    one()?.is_none().then_some(Part::Counter { name, join, style })
}

fn counter_name(word: &str) -> Option<Arc<str>> {
    let no = ["none", "inherit", "initial", "unset", "revert", "revert-layer", "default"];
    (!no.iter().any(|w| word.eq_ignore_ascii_case(w))).then(|| word.into())
}

/// `counter-reset`, `counter-increment` and `counter-set`: names, each with a number.
pub type Changes = Option<Arc<[(Arc<str>, i32)]>>;

pub fn changes(v: &[CV], number: i32) -> Option<Changes> {
    if crate::values::keyword(v).as_deref() == Some("none") {
        return Some(None);
    }
    let mut out: Vec<(Arc<str>, i32)> = Vec::new();
    let mut numbered = true;
    for c in significant(v) {
        match c {
            CV::Token(Token::Number(n)) if !numbered && n.fract() == 0.0 => {
                out.last_mut()?.1 = *n as i32;
                numbered = true;
            }
            c => {
                out.push((counter_name(c.ident()?)?, number));
                numbered = false;
            }
        }
    }
    (!out.is_empty()).then(|| Some(out.into()))
}

pub fn changes_text(c: &Changes) -> String {
    let Some(c) = c else { return "none".into() };
    c.iter().map(|(n, v)| format!("{n} {v}")).collect::<Vec<_>>().join(" ")
}

#[derive(Debug, Clone, PartialEq)]
enum System {
    Cyclic,
    Numeric,
    Alphabetic,
    Symbolic,
    Additive,
    Fixed(i64),
    Extends(String),
}

/// `@counter-style`: what it says (`None`: nothing).
#[derive(Debug, Clone, Default)]
pub struct CounterStyle {
    system: Option<System>,
    symbols: Vec<String>,
    /// The largest first.
    additive: Vec<(i64, String)>,
    prefix: Option<String>,
    suffix: Option<String>,
    negative: Option<(String, String)>,
    /// (Empty: `auto`.)
    range: Option<Vec<(i64, i64)>>,
    pad: Option<(usize, String)>,
    fallback: Option<String>,
}

/// The names every browser knows (CSS Counter Styles 3 §6 and §7), which are written in
/// small letters whatever a page writes. Oxide draws some of the Asian ones as `decimal`.
const KNOWN: &[&str] = &[
    "decimal",
    "decimal-leading-zero",
    "arabic-indic",
    "armenian",
    "upper-armenian",
    "lower-armenian",
    "bengali",
    "cambodian",
    "khmer",
    "cjk-decimal",
    "devanagari",
    "georgian",
    "gujarati",
    "gurmukhi",
    "hebrew",
    "kannada",
    "lao",
    "malayalam",
    "mongolian",
    "myanmar",
    "oriya",
    "persian",
    "lower-roman",
    "upper-roman",
    "tamil",
    "telugu",
    "thai",
    "tibetan",
    "lower-alpha",
    "lower-latin",
    "upper-alpha",
    "upper-latin",
    "lower-greek",
    "hiragana",
    "hiragana-iroha",
    "katakana",
    "katakana-iroha",
    "disc",
    "circle",
    "square",
    "disclosure-open",
    "disclosure-closed",
    "cjk-earthly-branch",
    "cjk-heavenly-stem",
    "japanese-informal",
    "japanese-formal",
    "korean-hangul-formal",
    "korean-hanja-informal",
    "korean-hanja-formal",
    "simp-chinese-informal",
    "simp-chinese-formal",
    "trad-chinese-informal",
    "trad-chinese-formal",
    "cjk-ideographic",
    "ethiopic-numeric",
    "korean-hangul",
    "korean-hanja",
    "nko-ordinal",
];

fn folded(name: &str) -> String {
    let lower = name.to_ascii_lowercase();
    if KNOWN.contains(&lower.as_str()) { lower } else { name.to_string() }
}

/// The name of a style another one goes by.
fn style_name(c: &CV) -> Option<String> {
    Some(folded(&counter_name(c.ident()?)?))
}

/// The name an `@counter-style` rule gives, if it may.
pub fn rule_name(prelude: &[CV]) -> Option<String> {
    let mut words = prelude.iter().filter(|c| !c.is_ws());
    let name = style_name(words.next()?).filter(|_| words.next().is_none())?;
    let reserved = ["decimal", "disc", "circle", "square", "disclosure-open", "disclosure-closed"];
    (!reserved.contains(&name.as_str())).then_some(name)
}

/// The descriptors of an `@counter-style` that make sense, in the standard's form.
pub fn descriptors(css: &str) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    for d in crate::parser::parse_style_attribute(css) {
        let v: Vec<&CV> = significant(&d.value).collect();
        let name = d.name.to_ascii_lowercase();
        if let Some(text) = descriptor(&name, &v) {
            out.retain(|(n, _)| *n != name);
            out.push((name, text));
        }
    }
    out
}

/// One descriptor in the standard's form. `None`: it makes no sense.
fn descriptor(name: &str, v: &[&CV]) -> Option<String> {
    let css = |c: &CV| crate::parser::to_css(std::slice::from_ref(c));
    let all = |v: &[&CV]| v.iter().map(|c| css(c)).collect::<Vec<_>>().join(" ");
    if name == "speak-as" {
        let [one] = v else { return None };
        return style_name(one);
    }
    CounterStyle::default().set(name, v)?;
    let numbers_first = |p: &[&CV]| match p {
        [a, b] if integer(a).is_none() => format!("{} {}", css(b), css(a)),
        p => all(p),
    };
    Some(match name {
        "system" => match v {
            [a, b] if integer(b).is_none() => format!("{} {}", css(a).to_ascii_lowercase(), folded_css(b)?),
            v => all(v).to_ascii_lowercase(),
        },
        "fallback" => folded_css(v.first()?)?,
        "pad" | "additive-symbols" => v.split(|c| matches!(c, CV::Token(Token::Comma))).map(numbers_first).collect::<Vec<_>>().join(", "),
        "range" => v.split(|c| matches!(c, CV::Token(Token::Comma))).map(all).collect::<Vec<_>>().join(", ").to_ascii_lowercase(),
        "symbols" | "prefix" | "suffix" | "negative" => all(v),
        _ => return None,
    })
}

fn folded_css(c: &CV) -> Option<String> {
    let mut out = String::new();
    Token::Ident(style_name(c)?).to_css(&mut out);
    Some(out)
}

/// A symbol: a string or a word.
fn symbol(c: &CV) -> Option<String> {
    match c {
        CV::Token(Token::String(s)) => Some(s.clone()),
        c => counter_name(c.ident()?).map(|n| n.to_string()),
    }
}

fn integer(c: &CV) -> Option<i64> {
    match c {
        CV::Token(Token::Number(n)) if n.fract() == 0.0 => Some(*n as i64),
        _ => None,
    }
}

impl CounterStyle {
    /// From its descriptors. `None`: it lacks what it needs.
    pub fn parse(descriptors: &[Declaration]) -> Option<Self> {
        let mut s = Self::default();
        for d in descriptors {
            let v: Vec<&CV> = significant(&d.value).collect();
            // (A descriptor that makes no sense is left out.)
            let _ = s.set(&d.name, &v);
        }
        let enough = match s.system.as_ref().unwrap_or(&System::Symbolic) {
            System::Cyclic | System::Symbolic | System::Fixed(_) => !s.symbols.is_empty(),
            System::Numeric | System::Alphabetic => s.symbols.len() > 1,
            System::Additive => !s.additive.is_empty(),
            System::Extends(_) => s.symbols.is_empty() && s.additive.is_empty(),
        };
        enough.then_some(s)
    }

    fn set(&mut self, name: &str, v: &[&CV]) -> Option<()> {
        let word = |c: &CV| c.ident().map(str::to_ascii_lowercase);
        match name.to_ascii_lowercase().as_str() {
            "system" => {
                self.system = Some(match (word(v.first()?)?.as_str(), &v[1..]) {
                    ("cyclic", []) => System::Cyclic,
                    ("numeric", []) => System::Numeric,
                    ("alphabetic", []) => System::Alphabetic,
                    ("symbolic", []) => System::Symbolic,
                    ("additive", []) => System::Additive,
                    ("fixed", []) => System::Fixed(1),
                    ("fixed", [n]) => System::Fixed(integer(n)?),
                    ("extends", [n]) => System::Extends(style_name(n)?),
                    _ => return None,
                });
            }
            "symbols" => {
                let all: Vec<_> = v.iter().map(|c| symbol(c)).collect::<Option<_>>()?;
                if all.is_empty() {
                    return None;
                }
                self.symbols = all;
            }
            "additive-symbols" => {
                let mut out = Vec::new();
                for pair in v.split(|c| matches!(c, CV::Token(Token::Comma))) {
                    let [a, b] = pair else { return None };
                    let (n, s) = integer(a).zip(symbol(b)).or_else(|| integer(b).zip(symbol(a)))?;
                    if n < 0 || out.last().is_some_and(|(last, _)| *last <= n) {
                        return None;
                    }
                    out.push((n, s));
                }
                self.additive = out;
            }
            "prefix" | "suffix" => {
                let [one] = v else { return None };
                let text = Some(symbol(one)?);
                if name.eq_ignore_ascii_case("prefix") { self.prefix = text } else { self.suffix = text }
            }
            "negative" => {
                self.negative = Some(match v {
                    [a] => (symbol(a)?, String::new()),
                    [a, b] => (symbol(a)?, symbol(b)?),
                    _ => return None,
                });
            }
            "pad" => {
                let [a, b] = v else { return None };
                let (n, s) = integer(a).zip(symbol(b)).or_else(|| integer(b).zip(symbol(a)))?;
                self.pad = Some((usize::try_from(n).ok()?, s));
            }
            "range" => {
                if let [one] = v
                    && word(one).as_deref() == Some("auto")
                {
                    self.range = Some(Vec::new());
                    return Some(());
                }
                let end = |c: &CV, infinite: i64| if word(c).as_deref() == Some("infinite") { Some(infinite) } else { integer(c) };
                let pairs = v.split(|c| matches!(c, CV::Token(Token::Comma))).map(|p| {
                    let [a, b] = p else { return None };
                    let (a, b) = (end(a, i64::MIN)?, end(b, i64::MAX)?);
                    (a <= b).then_some((a, b))
                });
                self.range = Some(pairs.collect::<Option<_>>()?);
            }
            "fallback" => {
                let [one] = v else { return None };
                self.fallback = Some(style_name(one)?);
            }
            _ => {}
        }
        Some(())
    }

    /// With what it doesn't say taken from `base`.
    fn over(&self, base: &CounterStyle) -> CounterStyle {
        CounterStyle {
            system: base.system.clone(),
            symbols: base.symbols.clone(),
            additive: base.additive.clone(),
            prefix: self.prefix.clone().or_else(|| base.prefix.clone()),
            suffix: self.suffix.clone().or_else(|| base.suffix.clone()),
            negative: self.negative.clone().or_else(|| base.negative.clone()),
            range: self.range.clone().or_else(|| base.range.clone()),
            pad: self.pad.clone().or_else(|| base.pad.clone()),
            fallback: self.fallback.clone().or_else(|| base.fallback.clone()),
        }
    }

    /// `n` in it, without what goes around. `None`: it has no way to write that.
    fn write(&self, n: i64) -> Option<String> {
        let system = self.system.as_ref().unwrap_or(&System::Symbolic);
        let (least, most) = match system {
            System::Alphabetic | System::Symbolic => (1, i64::MAX),
            System::Additive => (0, i64::MAX),
            _ => (i64::MIN, i64::MAX),
        };
        let fits = match self.range.as_deref() {
            Some([]) | None => (least..=most).contains(&n),
            Some(r) => r.iter().any(|(a, b)| (*a..=*b).contains(&n)),
        };
        if !fits {
            return None;
        }
        let signed = n < 0 && !matches!(system, System::Cyclic | System::Fixed(_));
        let mut v = if signed { n.unsigned_abs() } else { 0 };
        if n >= 0 {
            v = n as u64;
        }
        let (count, symbols) = (self.symbols.len() as u64, &self.symbols);
        let mut out = String::new();
        match system {
            System::Cyclic => out += &symbols[(n - 1).rem_euclid(count as i64) as usize],
            System::Fixed(first) => out += symbols.get(usize::try_from(n.checked_sub(*first)?).ok()?)?,
            System::Symbolic => {
                let times = v.checked_sub(1)? / count + 1;
                let one = &symbols[((v - 1) % count) as usize];
                if times as usize > MAX_LENGTH || one.len() * times as usize > MAX_LENGTH {
                    return None;
                }
                out = one.repeat(times as usize);
            }
            System::Alphabetic | System::Numeric => {
                let alphabetic = *system == System::Alphabetic;
                let mut digits = Vec::new();
                while v > 0 {
                    v -= u64::from(alphabetic);
                    digits.push(&symbols[(v % count) as usize]);
                    v /= count;
                }
                if digits.is_empty() {
                    digits.extend((!alphabetic).then(|| &symbols[0]));
                }
                digits.iter().rev().for_each(|d| out += d);
            }
            System::Additive => {
                if v == 0 {
                    out += &self.additive.iter().find(|(w, _)| *w == 0)?.1;
                }
                for (w, s) in self.additive.iter().filter(|(w, _)| *w > 0) {
                    let times = v / *w as u64;
                    if out.len() + times as usize * s.len().max(1) > MAX_LENGTH {
                        return None;
                    }
                    out += &s.repeat(times as usize);
                    v -= times * *w as u64;
                }
                if v > 0 {
                    return None;
                }
            }
            System::Extends(_) => return None,
        }
        let (before, after) = self.negative.as_ref().map_or(("-", ""), |(a, b)| (a.as_str(), b.as_str()));
        if let Some((least, pad)) = &self.pad {
            let has = out.chars().count() + if signed { before.chars().count() + after.chars().count() } else { 0 };
            let missing = least.saturating_sub(has);
            if missing * pad.len().max(1) > MAX_LENGTH {
                return None;
            }
            out.insert_str(0, &pad.repeat(missing));
        }
        (out.len() <= MAX_LENGTH).then(|| if signed { format!("{before}{out}{after}") } else { out })
    }
}

/// The styles every page has besides `decimal` and those of a single sign.
fn predefined(name: &str) -> Option<CounterStyle> {
    let of = |system, symbols: Vec<String>| CounterStyle { system: Some(system), symbols, ..Default::default() };
    let chars = |s: &str| s.chars().map(String::from).collect::<Vec<_>>();
    let additive = |s: &str| {
        let pairs = s.split(' ').filter_map(|p| p.split_once(':'));
        let additive = pairs.filter_map(|(n, s)| Some((n.parse().ok()?, s.to_string()))).collect();
        CounterStyle { system: Some(System::Additive), additive, range: Some(vec![(1, 3999)]), ..Default::default() }
    };
    let first_digit = match name {
        "decimal" | "decimal-leading-zero" => '0',
        "arabic-indic" => '\u{660}',
        "persian" => '\u{6f0}',
        "devanagari" => '\u{966}',
        "bengali" => '\u{9e6}',
        "gurmukhi" => '\u{a66}',
        "gujarati" => '\u{ae6}',
        "oriya" => '\u{b66}',
        "tamil" => '\u{be6}',
        "telugu" => '\u{c66}',
        "kannada" => '\u{ce6}',
        "malayalam" => '\u{d66}',
        "thai" => '\u{e50}',
        "lao" => '\u{ed0}',
        "tibetan" => '\u{f20}',
        "myanmar" => '\u{1040}',
        "khmer" | "cambodian" => '\u{17e0}',
        "mongolian" => '\u{1810}',
        _ => {
            return Some(match name {
                "lower-alpha" | "lower-latin" => of(System::Alphabetic, chars("abcdefghijklmnopqrstuvwxyz")),
                "upper-alpha" | "upper-latin" => of(System::Alphabetic, chars("ABCDEFGHIJKLMNOPQRSTUVWXYZ")),
                "lower-greek" => of(System::Alphabetic, chars("αβγδεζηθικλμνξοπρστυφχψω")),
                "lower-roman" => additive("1000:m 900:cm 500:d 400:cd 100:c 90:xc 50:l 40:xl 10:x 9:ix 5:v 4:iv 1:i"),
                "upper-roman" => additive("1000:M 900:CM 500:D 400:CD 100:C 90:XC 50:L 40:XL 10:X 9:IX 5:V 4:IV 1:I"),
                "armenian" | "upper-armenian" | "lower-armenian" => {
                    // Thirty-six letters in a row: the ones, tens, hundreds and thousands.
                    let first = if name == "lower-armenian" { 0x561 } else { 0x531 };
                    let letter = |i: u32| char::from_u32(first + i).map(String::from);
                    let of = |i: u32| Some((i64::from(i % 9 + 1) * 10i64.pow(i / 9), letter(i)?));
                    CounterStyle {
                        system: Some(System::Additive),
                        additive: (0..36).rev().filter_map(of).collect(),
                        range: Some(vec![(1, 9999)]),
                        ..Default::default()
                    }
                }
                "hebrew" => CounterStyle {
                    range: Some(vec![(1, 10999)]),
                    ..additive(
                        "10000:י׳ 9000:ט׳ 8000:ח׳ 7000:ז׳ 6000:ו׳ 5000:ה׳ 4000:ד׳ 3000:ג׳ 2000:ב׳ 1000:א׳ 400:ת 300:ש 200:ר 100:ק 90:צ \
                         80:פ 70:ע 60:ס 50:נ 40:מ 30:ל 20:כ 19:יט 18:יח 17:יז 16:טז 15:טו 10:י 9:ט 8:ח 7:ז 6:ו 5:ה 4:ד 3:ג 2:ב 1:א",
                    )
                },
                "georgian" => CounterStyle {
                    range: Some(vec![(1, 19999)]),
                    ..additive(
                        "10000:ჵ 9000:ჰ 8000:ჯ 7000:ჴ 6000:ხ 5000:ჭ 4000:წ 3000:ძ 2000:ც 1000:ჩ 900:შ 800:ყ 700:ღ 600:ქ 500:ფ 400:ჳ 300:ტ \
                         200:ს 100:რ 90:ჟ 80:პ 70:ო 60:ჲ 50:ნ 40:მ 30:ლ 20:კ 10:ი 9:თ 8:ჱ 7:ზ 6:ვ 5:ე 4:დ 3:გ 2:ბ 1:ა",
                    )
                },
                "cjk-earthly-branch" => {
                    CounterStyle { suffix: Some("、".into()), ..of(System::Fixed(1), chars("子丑寅卯辰巳午未申酉戌亥")) }
                }
                "cjk-heavenly-stem" => {
                    CounterStyle { suffix: Some("、".into()), ..of(System::Fixed(1), chars("甲乙丙丁戊己庚辛壬癸")) }
                }
                "cjk-decimal" => CounterStyle {
                    suffix: Some("、".into()),
                    range: Some(vec![(0, i64::MAX)]),
                    ..of(System::Numeric, chars("〇一二三四五六七八九"))
                },
                "hiragana" | "katakana" => {
                    let kana = "あいうえおかきくけこさしすせそたちつてとなにぬねのはひふへほまみむめもやゆよらりるれろわゐゑをん";
                    let shift = if name == "katakana" { 0x60 } else { 0 };
                    let kana: String = kana.chars().filter_map(|c| char::from_u32(c as u32 + shift)).collect();
                    CounterStyle { suffix: Some("、".into()), ..of(System::Alphabetic, chars(&kana)) }
                }
                _ => return None,
            });
        }
    };
    let digits = (0..10).filter_map(|i| char::from_u32(first_digit as u32 + i)).map(String::from).collect();
    let pad = (name == "decimal-leading-zero").then(|| (2, "0".to_string()));
    Some(CounterStyle { pad, ..of(System::Numeric, digits) })
}

/// The `@counter-style`s of a page.
#[derive(Debug, Default)]
pub struct CounterStyles(pub HashMap<String, Arc<CounterStyle>>);

impl CounterStyles {
    fn find(&self, name: &str) -> Option<CounterStyle> {
        let mut chain: Vec<&Arc<CounterStyle>> = Vec::new();
        let mut name = name.to_string();
        // (One that extends itself, however far around, extends `decimal`.)
        let base = loop {
            let Some(own) = self.0.get(&name).filter(|o| chain.len() < 20 && !chain.iter().any(|c| Arc::ptr_eq(c, o))) else {
                break predefined(&name.to_ascii_lowercase()).or_else(|| predefined("decimal").filter(|_| !chain.is_empty()))?;
            };
            match &own.system {
                Some(System::Extends(of)) => {
                    chain.push(own);
                    name = of.clone();
                }
                _ => break (**own).clone(),
            }
        };
        Some(chain.into_iter().rev().fold(base, |base, own| own.over(&base)))
    }

    /// What `counter()` writes for `n`.
    pub fn text(&self, n: i64, style: &ListStyleType) -> String {
        match style {
            ListStyleType::None => String::new(),
            ListStyleType::Disc => "•".into(),
            ListStyleType::Circle => "◦".into(),
            ListStyleType::Square => "▪".into(),
            ListStyleType::DisclosureOpen => "▾".into(),
            ListStyleType::DisclosureClosed => "▸".into(),
            ListStyleType::Decimal => n.to_string(),
            ListStyleType::Text(t) => t.to_string(),
            ListStyleType::Named(name) => {
                let mut name = name.to_string();
                for _ in 0..10 {
                    let Some(s) = self.find(&name) else { break };
                    if let Some(t) = s.write(n) {
                        return t;
                    }
                    name = s.fallback.unwrap_or_else(|| "decimal".into());
                }
                n.to_string()
            }
        }
    }

    /// What stands before the `n`th list item.
    pub fn marker(&self, n: i64, style: &ListStyleType) -> String {
        let text = self.text(n, style);
        match style {
            ListStyleType::Decimal => format!("{text}."),
            ListStyleType::Named(name) => {
                let s = self.find(name);
                let of = |f: fn(&CounterStyle) -> &Option<String>| s.as_ref().and_then(|s| f(s).clone());
                // (The space after it is there already.)
                let suffix = of(|s| &s.suffix).unwrap_or_else(|| ".".into());
                format!("{}{text}{}", of(|s| &s.prefix).unwrap_or_default(), suffix.trim_end())
            }
            _ => text,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser::{Rule, parse_stylesheet};

    fn named(n: &str) -> ListStyleType {
        ListStyleType::word(n).unwrap()
    }

    #[test]
    fn numbers_are_written_in_many_ways() {
        let s = CounterStyles::default();
        let text = |n, style: &str| s.text(n, &named(style));
        assert_eq!([text(1, "lower-alpha"), text(27, "upper-latin"), text(0, "lower-alpha")], ["a", "AA", "0"]);
        assert_eq!([text(1994, "upper-roman"), text(4, "lower-roman"), text(4000, "lower-roman")], ["MCMXCIV", "iv", "4000"]);
        assert_eq!([text(7, "decimal-leading-zero"), text(-7, "decimal-leading-zero"), text(-3, "decimal")], ["07", "-7", "-3"]);
        assert_eq!(
            [text(1996, "armenian"), text(15, "hebrew"), text(11, "georgian"), text(2, "cjk-heavenly-stem")],
            ["ՌՋՂԶ", "טו", "ია", "乙"]
        );
        assert_eq!([text(25, "lower-greek"), text(12, "thai"), text(2, "katakana")], ["αα", "๑๒", "イ"]);
        assert_eq!([text(5, "nobody"), text(5, "disc"), text(5, "none")], ["5", "•", ""]);
        assert_eq!(
            [s.marker(3, &named("decimal")), s.marker(3, &named("lower-roman")), s.marker(3, &named("circle"))],
            ["3.", "iii.", "◦"]
        );
    }

    #[test]
    fn the_style_in_the_strongest_layer_counts() {
        let css = "@layer b, a; @layer a { @counter-style x { symbols: A } } @layer b { @counter-style x { symbols: B } }
                   @counter-style y { symbols: C } @layer a { @counter-style y { symbols: D } }";
        let doc = oxide_html::parse("");
        let s = crate::compute_styles(&doc, &[&parse_stylesheet(css)], &Default::default()).counter_styles();
        assert_eq!([s.text(1, &named("x")), s.text(1, &named("y"))], ["A", "C"]);
    }

    #[test]
    fn descriptors_have_one_form() {
        let of = |css: &str| descriptors(css).into_iter().map(|(n, v)| format!("{n}: {v}")).collect::<Vec<_>>().join("; ");
        assert_eq!(
            of("system: FIXED 3; pad: 'x' 2; symbols: a \"b\"; nope: 1; range: 0 -1"),
            "system: fixed 3; pad: 2 \"x\"; symbols: a \"b\""
        );
        assert_eq!(
            of("additive-symbols: 'V' 5, 1 I; fallback: Upper-Roman; suffix: a b"),
            "additive-symbols: 5 \"V\", 1 I; fallback: upper-roman"
        );
        let name = |s: &str| rule_name(&crate::parser::parse_values(s));
        assert_eq!([name(" Foo "), name("LOWER-alpha")], [Some("Foo".into()), Some("lower-alpha".into())]);
        assert_eq!([name("decimal"), name("none"), name("a b"), name("1"), name("")], [const { None }; 5]);
    }

    #[test]
    fn pages_have_counter_styles_of_their_own() {
        let sheet = parse_stylesheet(
            "@counter-style stars { system: symbolic; symbols: '*' x; suffix: ' ' } @counter-style dice { system: fixed 2; symbols: a b; fallback: stars }
             @counter-style more { system: extends dice; prefix: '<'; suffix: '>' } @counter-style round { system: extends round }
             @counter-style on { system: cyclic; symbols: '+' '-' } @counter-style sum { system: additive; additive-symbols: 5 V, 1 I; range: 2 9; negative: '(' ')'; pad: 4 '_' }
             @counter-style bad { system: numeric; symbols: a } @counter-style none { symbols: a }",
        );
        let of = |r: &Rule| if let Rule::CounterStyle(n, s) = r { Some((n.clone(), s.clone())) } else { None };
        let s = CounterStyles(sheet.rules.iter().filter_map(of).collect());
        assert_eq!(s.0.len(), 6);
        let text = |n, style: &str| s.text(n, &named(style));
        assert_eq!([text(1, "stars"), text(4, "stars"), text(100_000, "stars")], ["*", "xx", "100000"]);
        assert_eq!([text(2, "dice"), text(3, "dice"), text(4, "dice")], ["a", "b", "xx"]);
        assert_eq!([s.marker(2, &named("more")), s.marker(1, &named("stars"))], ["<a>", "*"]);
        assert_eq!([text(3, "round"), text(0, "on"), text(-1, "on"), text(3, "on")], ["3", "-", "+", "+"]);
        assert_eq!([text(7, "sum"), text(1, "sum"), text(10, "sum")], ["_VII", "1", "10"]);
    }
}
