//! Which of a font's own ways to draw letters are used: `font-feature-settings` and the
//! properties of `font-variant`.

use std::sync::{Arc, LazyLock, OnceLock};

use crate::parser::ComponentValue as CV;
use crate::tokenizer::Token;
use crate::values::significant;

/// A feature of a font (its OpenType tag) and what it is set to.
pub type Feature = ([u8; 4], u32);

/// Most features one element can ask for by name.
const MAX: usize = 32;

/// What the properties say; they are all inherited. The words of each are bits, in the order
/// of [`words`].
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Letters {
    pub settings: Vec<Feature>,
    pub numeric: u16,
    pub ligatures: u16,
    pub caps: u16,
    pub position: u16,
    pub kerning: u16,
    made: Made,
}

/// The features all of it comes to, once text asked for them (thousands of words do). A copy,
/// which is what gets changed, works them out for itself.
#[derive(Debug, Default)]
struct Made(OnceLock<Option<Arc<Vec<Feature>>>>);

impl Clone for Made {
    fn clone(&self) -> Self {
        Self::default()
    }
}

impl PartialEq for Made {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

pub fn usual() -> Arc<Letters> {
    static USUAL: LazyLock<Arc<Letters>> = LazyLock::new(Default::default);
    USUAL.clone()
}

/// A word, which others it can't be with (those of the same number), and what it sets.
type Word = (&'static str, u8, &'static [Feature]);

const NUMERIC: &[Word] = &[
    ("lining-nums", 0, &[(*b"lnum", 1)]),
    ("oldstyle-nums", 0, &[(*b"onum", 1)]),
    ("proportional-nums", 1, &[(*b"pnum", 1)]),
    ("tabular-nums", 1, &[(*b"tnum", 1)]),
    ("diagonal-fractions", 2, &[(*b"frac", 1)]),
    ("stacked-fractions", 2, &[(*b"afrc", 1)]),
    ("ordinal", 3, &[(*b"ordn", 1)]),
    ("slashed-zero", 4, &[(*b"zero", 1)]),
];
const LIGATURES: &[Word] = &[
    ("common-ligatures", 0, &[(*b"liga", 1), (*b"clig", 1)]),
    ("no-common-ligatures", 0, &[(*b"liga", 0), (*b"clig", 0)]),
    ("discretionary-ligatures", 1, &[(*b"dlig", 1)]),
    ("no-discretionary-ligatures", 1, &[(*b"dlig", 0)]),
    ("historical-ligatures", 2, &[(*b"hlig", 1)]),
    ("no-historical-ligatures", 2, &[(*b"hlig", 0)]),
    ("contextual", 3, &[(*b"calt", 1)]),
    ("no-contextual", 3, &[(*b"calt", 0)]),
    ("none", ALONE, &[(*b"liga", 0), (*b"clig", 0), (*b"dlig", 0), (*b"hlig", 0), (*b"calt", 0)]),
];
const CAPS: &[Word] = &[
    ("small-caps", ALONE, &[(*b"smcp", 1)]),
    ("all-small-caps", ALONE, &[(*b"c2sc", 1), (*b"smcp", 1)]),
    ("petite-caps", ALONE, &[(*b"pcap", 1)]),
    ("all-petite-caps", ALONE, &[(*b"c2pc", 1), (*b"pcap", 1)]),
    ("unicase", ALONE, &[(*b"unic", 1)]),
    ("titling-caps", ALONE, &[(*b"titl", 1)]),
];
const POSITION: &[Word] = &[("sub", ALONE, &[(*b"subs", 1)]), ("super", ALONE, &[(*b"sups", 1)])];
const KERNING: &[Word] = &[("normal", ALONE, &[(*b"kern", 1)]), ("none", ALONE, &[(*b"kern", 0)])];

/// The number of a word that can't be with any other.
const ALONE: u8 = 255;

/// The parts of `font-variant`.
const VARIANTS: [&str; 4] = ["font-variant-ligatures", "font-variant-caps", "font-variant-numeric", "font-variant-position"];

/// The words of a property, and the one for none of them.
fn words(name: &str) -> (&'static [Word], &'static str) {
    match name {
        "font-variant-numeric" => (NUMERIC, "normal"),
        "font-variant-ligatures" => (LIGATURES, "normal"),
        "font-variant-caps" => (CAPS, "normal"),
        "font-variant-position" => (POSITION, "normal"),
        "font-kerning" => (KERNING, "auto"),
        _ => (&[], ""),
    }
}

/// The value of a property made of words.
pub fn parse(name: &str, v: &[CV]) -> Option<u16> {
    let (known, usual) = words(name);
    let given: Vec<String> = significant(v).map(|c| c.ident().map(str::to_ascii_lowercase)).collect::<Option<_>>()?;
    match &given[..] {
        [] => None,
        [one] if one == usual => Some(0),
        _ => {
            let mut all: u16 = 0;
            for g in &given {
                let i = known.iter().position(|w| w.0 == g)?;
                let clash = |j: usize| known[j].1 == known[i].1 || known[j].1 == ALONE || known[i].1 == ALONE;
                if (0..known.len()).any(|j| all & 1 << j != 0 && clash(j)) {
                    return None;
                }
                all |= 1 << i;
            }
            Some(all)
        }
    }
}

pub fn to_css(name: &str, value: u16) -> String {
    let (known, usual) = words(name);
    let all: Vec<&str> = known.iter().enumerate().filter(|(i, _)| value & 1 << i != 0).map(|(_, w)| w.0).collect();
    if all.is_empty() { usual.into() } else { all.join(" ") }
}

/// `font-variant` in its parts (none if it says nothing known).
pub fn variants(v: &[CV]) -> Vec<(String, Vec<CV>)> {
    let ident = |s: &str| CV::Token(Token::Ident(s.into()));
    let mut parts: [Vec<CV>; 4] = Default::default();
    let given: Vec<&CV> = significant(v).collect();
    match &given[..] {
        [one] if one.ident().is_some_and(|i| i.eq_ignore_ascii_case("normal")) => {}
        [one] if one.ident().is_some_and(|i| i.eq_ignore_ascii_case("none")) => parts[0].push(ident("none")),
        _ => {
            for c in given {
                let Some(word) = c.ident().map(str::to_ascii_lowercase).filter(|w| w != "none") else { return Vec::new() };
                let Some(i) = VARIANTS.iter().position(|n| words(n).0.iter().any(|w| w.0 == word)) else { return Vec::new() };
                parts[i].extend([ident(&word), CV::Token(Token::Whitespace)]);
            }
            if VARIANTS.iter().zip(&parts).any(|(n, p)| !p.is_empty() && parse(n, p).is_none()) {
                return Vec::new();
            }
        }
    }
    let part = |p: Vec<CV>| if p.is_empty() { vec![ident("normal")] } else { p };
    VARIANTS.iter().zip(parts).map(|(n, p)| (n.to_string(), part(p))).collect()
}

/// `font-feature-settings`.
pub fn settings(v: &[CV]) -> Option<Vec<Feature>> {
    let given: Vec<&CV> = significant(v).collect();
    if matches!(&given[..], [one] if one.ident().is_some_and(|i| i.eq_ignore_ascii_case("normal"))) {
        return Some(Vec::new());
    }
    let mut all: Vec<Feature> = Vec::new();
    for part in given.split(|c| matches!(c, CV::Token(Token::Comma))) {
        let (CV::Token(Token::String(tag)), rest) = part.split_first()? else { return None };
        let tag: [u8; 4] = tag.as_bytes().try_into().ok().filter(|t: &[u8; 4]| t.iter().all(|b| (0x20..0x7f).contains(b)))?;
        let value = match rest {
            [] => 1,
            [CV::Token(Token::Number(n))] if *n >= 0.0 && n.fract() == 0.0 => *n as u32,
            [one] if one.ident().is_some_and(|i| i.eq_ignore_ascii_case("on")) => 1,
            [one] if one.ident().is_some_and(|i| i.eq_ignore_ascii_case("off")) => 0,
            _ => return None,
        };
        // (The last one counts.)
        all.retain(|f| f.0 != tag);
        all.push((tag, value));
    }
    all.truncate(MAX);
    Some(all)
}

impl Letters {
    /// All that text is shaped with, `None` where that is as usual.
    #[inline]
    pub fn features(&self) -> Option<Arc<Vec<Feature>>> {
        self.made.0.get_or_init(|| self.make().map(Arc::new)).clone()
    }

    fn make(&self) -> Option<Vec<Feature>> {
        let named =
            [(KERNING, self.kerning), (LIGATURES, self.ligatures), (CAPS, self.caps), (NUMERIC, self.numeric), (POSITION, self.position)];
        if self.settings.is_empty() && named.iter().all(|n| n.1 == 0) {
            return None;
        }
        let set = |(known, value): (&'static [Word], u16)| {
            known.iter().enumerate().filter(move |(i, _)| value & 1 << i != 0).flat_map(|(_, w)| w.2.iter().copied())
        };
        // (What is asked for by its tag goes before the rest.)
        let mut all: Vec<Feature> = named.into_iter().flat_map(set).filter(|f| self.settings.iter().all(|s| s.0 != f.0)).collect();
        all.extend(&self.settings);
        Some(all)
    }

    pub fn settings_to_css(&self) -> String {
        if self.settings.is_empty() {
            return "normal".into();
        }
        let one = |(tag, value): &Feature| {
            let tag = String::from_utf8_lossy(tag).replace('\\', "\\\\").replace('"', "\\\"");
            if *value == 1 { format!("\"{tag}\"") } else { format!("\"{tag}\" {value}") }
        };
        self.settings.iter().map(one).collect::<Vec<_>>().join(", ")
    }

    /// `font-variant`.
    pub fn variant_to_css(&self) -> String {
        let all = VARIANTS.iter().zip([self.ligatures, self.caps, self.numeric, self.position]).filter(|p| p.1 != 0);
        let all: Vec<String> = all.map(|(n, v)| to_css(n, v)).collect();
        if all.is_empty() { "normal".into() } else { all.join(" ") }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn letters(css: &str) -> Arc<Letters> {
        let doc = oxide_html::parse("<div><p>x</p></div>");
        let sheet = crate::parse_stylesheet(css);
        let styles = crate::compute_styles(&doc, &[&sheet], &crate::StyleContext::default());
        styles.get(doc.find_element("p").unwrap()).unwrap().letters.clone().into_arc()
    }

    #[test]
    fn features_of_fonts_are_asked_for_by_name_and_by_tag() {
        let l = letters("div { font-variant: tabular-nums small-caps } p { font-feature-settings: 'numr', \"liga\" off, 'tnum' 0 }");
        assert_eq!(*l.features().unwrap(), [(*b"smcp", 1), (*b"numr", 1), (*b"liga", 0), (*b"tnum", 0)]);
        assert_eq!(l.settings_to_css(), "\"numr\", \"liga\" 0, \"tnum\" 0");
        assert_eq!(l.variant_to_css(), "small-caps tabular-nums");
        assert_eq!(letters("div { font-variant-ligatures: none } p { font-variant: normal }").features(), None);
        assert_eq!(letters("p { font-kerning: none; font-variant-numeric: ordinal }").features().unwrap().len(), 2);
    }

    #[test]
    fn what_does_not_go_together_is_not_taken() {
        for css in
            ["font-variant-numeric: tabular-nums proportional-nums", "font-variant: small-caps unicase", "font-feature-settings: 'abc'"]
        {
            assert_eq!(letters(&format!("p {{ {css} }}")).features(), None, "{css}");
        }
    }
}
