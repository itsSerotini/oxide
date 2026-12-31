//! Selectors Level 4 subset: type, universal, id, class, attribute (all operators, `i`
//! flag), structural and logical pseudo-classes, pseudo-elements, and all four
//! combinators. Stored right-to-left for matching.

use oxide_html::checked::flag;
use oxide_html::{Atom, Document, NodeData, NodeId, form};
use smallvec::SmallVec;

use crate::parser::ComponentValue as CV;
use crate::tokenizer::Token;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Combinator {
    Descendant,
    Child,
    NextSibling,
    SubsequentSibling,
    /// `X::slotted(Y)`: from a slotted element (Y) to the slot it's assigned to (X).
    Slotted,
    /// `X::part(y)`: from what is in a shadow tree to the host (X) that shows it as `y`.
    Part,
}

impl Combinator {
    pub(crate) fn is_sibling(&self) -> bool {
        matches!(self, Combinator::NextSibling | Combinator::SubsequentSibling)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AttrOp {
    Exists,
    Equals,
    Includes,
    DashMatch,
    Prefix,
    Suffix,
    Substring,
}

#[derive(Debug, Clone, PartialEq)]
pub struct AttrSelector {
    pub name: Atom,
    pub op: AttrOp,
    pub value: String,
    pub case_insensitive: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Pseudo {
    FirstChild,
    LastChild,
    OnlyChild,
    FirstOfType,
    LastOfType,
    OnlyOfType,
    NthChild(i32, i32),
    NthLastChild(i32, i32),
    NthOfType(i32, i32),
    NthLastOfType(i32, i32),
    /// `:nth-child(… of S)`, or (`last`) `:nth-last-child(… of S)`.
    NthOf {
        step: (i32, i32),
        of: Vec<Selector>,
        last: bool,
    },
    Root,
    Empty,
    AnyLink,
    Checked,
    Disabled,
    Enabled,
    Not(Vec<Selector>),
    Is(Vec<Selector>),
    Where(Vec<Selector>),
    Hover,
    Active,
    Focus,
    FocusVisible,
    FocusWithin,
    Required,
    Optional,
    ReadOnly,
    ReadWrite,
    /// `:host` / `:host(sel)`: a shadow host, from its shadow tree's styles.
    Host(Option<Vec<Selector>>),
    /// `:fullscreen`: the page's fullscreen element (element state).
    Fullscreen,
    /// `:modal`: a dialog opened with `showModal()`, or the fullscreen element.
    Modal,
    /// `:has(…)`: relative selectors, whose leftmost compound is [`Pseudo::Anchor`].
    Has(Vec<Selector>),
    /// The element that a `:has()` is on.
    Anchor,
    /// `:scope`: where a query starts, the root otherwise.
    Scope,
    /// `&`: what the rule around this one is for; without one, the same as `:scope`.
    Nest,
    /// `:defined`: not a custom element that is yet to be defined.
    Defined,
    PlaceholderShown,
    Open,
    Lang(Vec<String>),
    /// `:dir(rtl)` (true) or `:dir(ltr)`.
    Rtl(bool),
    /// `:target`, `:indeterminate`, `:popover-open`, and Oxide's own `:-oxide-current`: what the
    /// page's process says of the element ([`flag`]).
    Flagged(u16),
    /// `:valid` (true) or `:invalid`.
    Valid(bool),
    /// `:user-valid` (true) or `:user-invalid`.
    UserValid(bool),
    /// `:in-range` (true) or `:out-of-range`.
    InRange(bool),
    /// Oxide's own `:-oxide-list`: a `<select>` that is a list box.
    List,
    /// The argument of `::part()`: names it has for the tree the rule is of.
    Part(Vec<Atom>),
    /// Recognised but unsupported (`:visited`, `:autofill`…): never matches.
    Never,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PseudoElement {
    Before,
    After,
    Marker,
    Placeholder,
    Selection,
    FirstLine,
    FirstLetter,
    Backdrop,
    FileSelectorButton,
    Scrollbar,
    /// Another one that browsers know, which nothing here has.
    Other,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Compound {
    pub tag: Option<Atom>,
    pub id: Option<Atom>,
    pub classes: SmallVec<[Atom; 2]>,
    pub attrs: Vec<AttrSelector>,
    pub pseudos: Vec<Pseudo>,
}

/// Large sites have 100,000 of these, so nothing is stored inline that most don't have.
#[derive(Debug, Clone, PartialEq)]
pub struct Selector {
    /// `compounds[0]` is the subject (rightmost).
    pub compounds: Box<[Compound]>,
    /// `combinators[i]` joins `compounds[i]` to `compounds[i + 1]`.
    pub combinators: SmallVec<[Combinator; 8]>,
    pub specificity: u32,
    pub pseudo_element: Option<PseudoElement>,
    /// Names some ancestors of the subject must have, as bits of [`Ancestors`].
    ancestors: [u16; 4],
}

/// The tag names, ids and classes of an element's ancestors as a Bloom filter: most rules
/// that need a certain ancestor are ruled out without a walk up the tree.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Ancestors([u64; Ancestors::BITS as usize / 64]);

impl Ancestors {
    const BITS: u32 = 512;
    /// In [`Selector::ancestors`]: nothing to look for.
    const NO_BIT: u16 = u16::MAX;
    /// Of an element without any.
    pub const NONE: Self = Self([0; Self::BITS as usize / 64]);
    /// When they aren't known: rules nothing out.
    pub const UNKNOWN: Self = Self([!0; Self::BITS as usize / 64]);

    fn bit(name: &Atom) -> u16 {
        (name.get_hash() % Self::BITS) as u16
    }

    /// Those of the children of `e`, whose own are `self`.
    pub fn and(mut self, e: &oxide_html::ElementData) -> Self {
        for name in std::iter::once(&e.name).chain(&e.id).chain(&e.classes) {
            let b = Self::bit(name) as usize;
            self.0[b / 64] |= 1 << (b % 64);
        }
        self
    }
}

/// The bits to look for: of the compounds that can only match an ancestor of the subject
/// (a host counts as the parent of what is in its shadow tree).
fn ancestor_bits(compounds: &[Compound], combinators: &[Combinator]) -> [u16; 4] {
    let mut out = [Ancestors::NO_BIT; 4];
    let mut free = out.iter_mut();
    for (c, how) in compounds.iter().skip(1).zip(combinators) {
        match how {
            // What is further out is around the slot, not the element.
            Combinator::Slotted | Combinator::Part => break,
            // A sibling; but what is around it is around the subject too.
            Combinator::NextSibling | Combinator::SubsequentSibling => continue,
            Combinator::Descendant | Combinator::Child => {}
        }
        // A tag name says little when there's something better.
        let named = c.id.iter().chain(&c.classes);
        let tag = c.tag.iter().filter(|_| c.id.is_none() && c.classes.is_empty());
        for (name, slot) in named.chain(tag).zip(&mut free) {
            *slot = Ancestors::bit(name);
        }
    }
    out
}

const A: u32 = 1 << 20;
const B: u32 = 1 << 10;
const C: u32 = 1;

pub fn specificity_parts(s: u32) -> (u32, u32, u32) {
    (s / A, (s % A) / B, s % B)
}

fn max_spec(list: &[Selector]) -> u32 {
    list.iter().map(|s| s.specificity).max().unwrap_or(0)
}

impl Compound {
    fn specificity(&self) -> u32 {
        let mut s = 0;
        if self.id.is_some() {
            s += A;
        }
        s += B * (self.classes.len() + self.attrs.len()) as u32;
        for p in &self.pseudos {
            let by = match p {
                Pseudo::Not(l) | Pseudo::Is(l) | Pseudo::Has(l) => max_spec(l),
                Pseudo::Host(Some(l)) | Pseudo::NthOf { of: l, .. } => max_spec(l).saturating_add(B),
                Pseudo::Where(_) | Pseudo::Anchor | Pseudo::Nest | Pseudo::Part(_) => 0,
                _ => B,
            };
            // (Rules in rules can add up to a lot.)
            s = s.saturating_add(by);
        }
        s.saturating_add(if self.tag.is_some() { C } else { 0 })
    }

    fn is_empty(&self) -> bool {
        self.tag.is_none() && self.id.is_none() && self.classes.is_empty() && self.attrs.is_empty() && self.pseudos.is_empty()
    }
}

// ---------------------------------------------------------------------------------------
// Parsing

/// Parses a comma-separated selector list. `None` if any selector is invalid (the whole
/// rule is then dropped, per spec).
pub fn parse_list(input: &[CV]) -> Option<Vec<Selector>> {
    let mut out = Vec::new();
    for part in input.split(|c| matches!(c, CV::Token(Token::Comma))) {
        out.push(parse_complex(part)?);
    }
    out.shrink_to_fit();
    (!out.is_empty()).then_some(out)
}

/// Whether `c` could match `el` if `:scope` were the right element: all else it says holds.
fn fits(c: &Compound, doc: &Document, state: &ElementState, el: NodeId) -> bool {
    if !names_scope(c) {
        return compound_matches(c, doc, state, el);
    }
    let Some(e) = doc.element(el) else { return true };
    c.tag.as_ref().is_none_or(|t| *t == e.name)
        && c.id.as_ref().is_none_or(|id| e.id.as_ref() == Some(id))
        && c.classes.iter().all(|cl| e.classes.contains(cl))
        && c.attrs.iter().all(|a| attr_matches(a, e.attr(&a.name)))
        && c.pseudos.iter().all(|p| match p {
            Pseudo::Is(l) | Pseudo::Where(l) => l.iter().any(|s| fits(s.subject(), doc, state, el)),
            _ => true,
        })
}

/// Whether `:scope` is anywhere in it.
fn names_scope(c: &Compound) -> bool {
    c.pseudos.iter().any(|p| match p {
        Pseudo::Scope | Pseudo::Nest => true,
        p => p.list().is_some_and(|l| l.iter().any(Selector::names_scope)),
    })
}

impl Pseudo {
    /// The selectors in it.
    fn list(&self) -> Option<&Vec<Selector>> {
        match self {
            Pseudo::Not(l) | Pseudo::Is(l) | Pseudo::Where(l) | Pseudo::Has(l) | Pseudo::Host(Some(l)) | Pseudo::NthOf { of: l, .. } => {
                Some(l)
            }
            _ => None,
        }
    }

    fn list_mut(&mut self) -> Option<&mut Vec<Selector>> {
        match self {
            Pseudo::Not(l) | Pseudo::Is(l) | Pseudo::Where(l) | Pseudo::Has(l) | Pseudo::Host(Some(l)) | Pseudo::NthOf { of: l, .. } => {
                Some(l)
            }
            _ => None,
        }
    }

    /// Whether `:host` is in it, or it is that.
    fn is_about_host(&self) -> bool {
        matches!(self, Pseudo::Host(_))
            || self.list().is_some_and(|l| l.iter().any(|s| s.compounds.iter().any(|c| c.pseudos.iter().any(Self::is_about_host))))
    }

    /// Whether a `:has()` is in it, or it is one.
    fn looks_inside(&self) -> bool {
        matches!(self, Pseudo::Has(_))
            || self.list().is_some_and(|l| l.iter().any(|s| s.compounds.iter().any(|c| c.pseudos.iter().any(Self::looks_inside))))
    }
}

/// The most that a selector in a nested rule may add up to, in names and conditions, with
/// those of the rules around it in place of each `&`.
const MAX_WEIGHT: usize = 1 << 14;

/// The selectors of a rule in another one, whose own are `parents`.
pub fn parse_nested(input: &[CV], parents: &[Selector]) -> Option<Vec<Selector>> {
    let nest = || Compound { pseudos: vec![Pseudo::Nest], ..Default::default() };
    // (`&` doesn't stand for a pseudo-element.)
    let parents: Vec<&Selector> = parents.iter().filter(|p| p.pseudo_element.is_none()).collect();
    let weight: usize = parents.iter().map(|p| p.weight()).sum();
    let mut out = Vec::new();
    let mut all = 0;
    for part in input.split(|c| matches!(c, CV::Token(Token::Comma))) {
        let part = trim(part);
        let mut s = match part.first()? {
            CV::Token(Token::Delim('>' | '+' | '~')) => parse_after(part, Some(nest()))?,
            _ => match parse_complex(part)? {
                s if s.nests() > 0 => s,
                _ => parse_after(part, Some(nest()))?,
            },
        };
        all += s.weight() + s.nests() * weight;
        if all > MAX_WEIGHT {
            return None;
        }
        if let Some(joined) = s.after(&parents) {
            out.extend(joined);
        } else {
            s.fill(&parents);
            // (See `parse_relative`.)
            let twice = |p: &Pseudo| matches!(p, Pseudo::Has(l) if l.iter().any(|s| s.compounds.iter().any(|c| c.pseudos.iter().any(Pseudo::looks_inside))));
            if s.compounds.iter().any(|c| c.pseudos.iter().any(twice)) {
                return None;
            }
            out.push(s);
        }
    }
    (!out.is_empty()).then_some(out)
}

/// The most rules around one that are written out: `.a, .b { .c {} }` as `.a .c, .b .c`.
const MAX_JOINED: usize = 8;

impl Selector {
    /// How many names and conditions are in it.
    fn weight(&self) -> usize {
        let pseudo = |p: &Pseudo| 1 + p.list().map_or(0, |l| l.iter().map(Self::weight).sum());
        self.compounds.iter().map(|c| 1 + c.classes.len() + c.attrs.len() + c.pseudos.iter().map(pseudo).sum::<usize>()).sum()
    }

    /// How many `&` are in it.
    fn nests(&self) -> usize {
        let pseudo = |p: &Pseudo| match p {
            Pseudo::Nest => 1,
            p => p.list().map_or(0, |l| l.iter().map(Self::nests).sum()),
        };
        self.compounds.iter().flat_map(|c| &c.pseudos).map(pseudo).sum()
    }

    /// Reckons again what follows from its parts.
    fn settle(&mut self) {
        self.specificity = self.compounds.iter().fold(0, |s, c| s.saturating_add(c.specificity()));
        if self.pseudo_element.is_some() || self.combinators.iter().any(|c| matches!(c, Combinator::Slotted | Combinator::Part)) {
            self.specificity = self.specificity.saturating_add(C);
        }
        self.ancestors = ancestor_bits(&self.compounds, &self.combinators);
    }

    /// Puts the selectors of the rule around it in place of each `&`.
    fn fill(&mut self, parents: &[&Selector]) {
        for p in self.compounds.iter_mut().flat_map(|c| &mut c.pseudos) {
            if *p == Pseudo::Nest {
                *p = Pseudo::Is(parents.iter().map(|p| (*p).clone()).collect());
            } else if let Some(l) = p.list_mut() {
                l.iter_mut().for_each(|s| s.fill(parents));
            }
        }
        self.settle();
    }

    /// If it begins with its only `&`: the same as selectors without one. They are found by
    /// their names, which those in an `:is()` aren't.
    fn after(&self, parents: &[&Selector]) -> Option<Vec<Selector>> {
        let (first, rest) = self.compounds.split_last()?;
        if parents.len() > MAX_JOINED || self.nests() != 1 || !first.pseudos.contains(&Pseudo::Nest) {
            return None;
        }
        let most = parents.iter().map(|p| p.specificity).max().unwrap_or(0);
        let join = |p: &&Selector| {
            let mut c = p.subject().clone();
            if (c.tag.is_some() && first.tag.is_some()) || (c.id.is_some() && first.id.is_some()) {
                return None;
            }
            c.tag = c.tag.or(first.tag.clone());
            c.id = c.id.or(first.id.clone());
            c.classes.extend(first.classes.iter().cloned());
            c.attrs.extend(first.attrs.iter().cloned());
            c.pseudos.extend(first.pseudos.iter().filter(|p| **p != Pseudo::Nest).cloned());
            c.pseudos.sort_by_key(|p| matches!(p, Pseudo::Has(_)));
            let compounds: Box<[Compound]> = rest.iter().cloned().chain([c]).chain(p.compounds[1..].iter().cloned()).collect();
            let combinators = self.combinators.iter().chain(&p.combinators).cloned().collect();
            let mut s = Selector { compounds, combinators, specificity: 0, pseudo_element: self.pseudo_element, ancestors: self.ancestors };
            s.settle();
            // (That of an `:is()`: of the one that counts most.)
            s.specificity = self.specificity.saturating_add(most);
            (s.compounds.len() <= MAX_COMPOUNDS).then_some(s)
        };
        parents.iter().map(join).collect()
    }
}

impl Selector {
    /// Whether what it matches depends on what `:scope` is.
    fn names_scope(&self) -> bool {
        self.compounds.iter().any(names_scope)
    }

    /// Whether it could match `el` for some `:scope`, going by what it says of `el` itself.
    pub fn fits_itself(&self, doc: &Document, state: &ElementState, el: NodeId) -> bool {
        fits(self.subject(), doc, state, el)
    }
}

impl Compound {
    /// Whether it is `:scope` and nothing else.
    fn is_scope(&self) -> bool {
        let only = |p: &Pseudo| match p {
            Pseudo::Scope | Pseudo::Nest => true,
            Pseudo::Is(l) | Pseudo::Where(l) => l.iter().any(|s| s.compounds.len() == 1 && s.compounds[0].is_scope()),
            _ => false,
        };
        self.tag.is_none()
            && self.id.is_none()
            && self.classes.is_empty()
            && self.attrs.is_empty()
            && !self.pseudos.is_empty()
            && self.pseudos.iter().all(only)
    }
}

/// The selectors of a rule in an `@scope`: what doesn't name `:scope` is looked for in it.
pub fn parse_scoped(input: &[CV]) -> Option<Vec<Selector>> {
    let scope = || {
        let scope = parse_complex(&[CV::Token(Token::Colon), CV::Token(Token::Ident("scope".into()))]).expect("it is one");
        Compound { pseudos: vec![Pseudo::Where(vec![scope])], ..Default::default() }
    };
    let one = |part: &[CV]| {
        let part = trim(part);
        match parse_complex(part) {
            Some(s) if s.compounds.iter().any(names_scope) => Some(s),
            _ => parse_after(part, Some(scope())),
        }
    };
    let list: Vec<Selector> = input.split(|c| matches!(c, CV::Token(Token::Comma))).map(one).collect::<Option<_>>()?;
    // (An empty one would be the scope alone.)
    list.iter().all(|s| s.compounds.len() > 1 || s.compounds.iter().any(names_scope)).then_some(list)
}

/// How many compounds a selector may have (`a b c` has three).
const MAX_COMPOUNDS: usize = 512;

/// Forgiving list for `:is()`/`:where()`: invalid entries are skipped.
fn parse_forgiving(input: &[CV]) -> Vec<Selector> {
    input.split(|c| matches!(c, CV::Token(Token::Comma))).filter_map(parse_complex).collect()
}

fn parse_complex(input: &[CV]) -> Option<Selector> {
    parse_after(input, None)
}

/// The arguments of `:has()`: as if each began with the element it is on.
fn parse_relative(input: &[CV]) -> Option<Vec<Selector>> {
    let anchor = || Compound { pseudos: vec![Pseudo::Anchor], ..Default::default() };
    let parse = |part: &[CV]| parse_after(trim(part), Some(anchor()));
    let list: Vec<Selector> = input.split(|c| matches!(c, CV::Token(Token::Comma))).map(parse).collect::<Option<_>>()?;
    // Not inside another one, however deep: matching would cost n² or more.
    let bad = |s: &Selector| {
        s.compounds.len() < 2 || s.pseudo_element.is_some() || s.compounds.iter().any(|c| c.pseudos.iter().any(Pseudo::looks_inside))
    };
    (!list.iter().any(bad)).then_some(list)
}

fn parse_after(input: &[CV], anchor: Option<Compound>) -> Option<Selector> {
    let mut compounds: Vec<Compound> = anchor.into_iter().collect();
    let mut combinators: Vec<Combinator> = Vec::new();
    let mut cur = Compound::default();
    let mut has_cur = false;
    let mut pending: Option<Combinator> = None;
    let mut pseudo_element = None;
    let mut i = 0;
    let toks = input;

    let flush = |cur: &mut Compound,
                 has: &mut bool,
                 compounds: &mut Vec<Compound>,
                 combinators: &mut Vec<Combinator>,
                 pending: &mut Option<Combinator>|
     -> Option<()> {
        if *has {
            if !compounds.is_empty() {
                combinators.push(pending.take().unwrap_or(Combinator::Descendant));
            } else if pending.is_some() {
                return None; // leading combinator
            }
            cur.attrs.shrink_to_fit();
            // The one that takes the most work comes last.
            cur.pseudos.sort_by_key(|p| matches!(p, Pseudo::Has(_)));
            cur.pseudos.shrink_to_fit();
            if compounds.len() >= MAX_COMPOUNDS {
                return None;
            }
            compounds.push(std::mem::take(cur));
            *has = false;
        }
        Some(())
    };

    while i < toks.len() {
        let t = &toks[i];
        // Anything after a pseudo-element other than state pseudos is invalid.
        if pseudo_element.is_some() && !matches!(t, CV::Token(Token::Colon) | CV::Token(Token::Whitespace)) {
            return None;
        }
        match t {
            CV::Token(Token::Whitespace) => {
                flush(&mut cur, &mut has_cur, &mut compounds, &mut combinators, &mut pending)?;
                i += 1;
                continue;
            }
            CV::Token(Token::Delim(c @ ('>' | '+' | '~'))) => {
                flush(&mut cur, &mut has_cur, &mut compounds, &mut combinators, &mut pending)?;
                if pending.is_some() || compounds.is_empty() {
                    return None;
                }
                pending = Some(match c {
                    '>' => Combinator::Child,
                    '+' => Combinator::NextSibling,
                    _ => Combinator::SubsequentSibling,
                });
            }
            // (`&div` is allowed too.)
            CV::Token(Token::Ident(name)) if !has_cur || (cur.tag.is_none() && matches!(toks[i - 1], CV::Token(Token::Delim('&')))) => {
                cur.tag = Some(Atom::from(name.to_ascii_lowercase()));
                has_cur = true;
            }
            CV::Token(Token::Delim('*')) if !has_cur => has_cur = true,
            CV::Token(Token::Delim('&')) => {
                cur.pseudos.push(Pseudo::Nest);
                has_cur = true;
            }
            CV::Token(Token::Hash(name, true)) => {
                cur.id = Some(Atom::from(name.as_str()));
                has_cur = true;
            }
            CV::Token(Token::Delim('.')) => {
                let CV::Token(Token::Ident(name)) = toks.get(i + 1)? else { return None };
                cur.classes.push(Atom::from(name.as_str()));
                has_cur = true;
                i += 1;
            }
            CV::Block { open: '[', contents } => {
                cur.attrs.push(parse_attr(contents)?);
                has_cur = true;
            }
            CV::Token(Token::Colon) => {
                let double = matches!(toks.get(i + 1), Some(CV::Token(Token::Colon)));
                if double {
                    i += 1;
                }
                let next = toks.get(i + 1)?;
                i += 1;
                match next {
                    CV::Token(Token::Ident(name)) => {
                        let lname = name.to_ascii_lowercase();
                        let legacy_element = matches!(lname.as_str(), "before" | "after" | "first-line" | "first-letter");
                        if double || legacy_element {
                            if pseudo_element.is_some() {
                                return None;
                            }
                            pseudo_element = Some(parse_pseudo_element(&lname)?);
                        } else if pseudo_element.is_some() {
                            // `::before:hover` etc.: state pseudos on pseudo-elements.
                            let part = matches!(pseudo_element, Some(PseudoElement::Other | PseudoElement::Scrollbar));
                            if !part && !matches!(lname.as_str(), "hover" | "focus" | "active" | "focus-visible" | "focus-within") {
                                return None;
                            }
                        } else {
                            cur.pseudos.push(parse_pseudo_class(&lname)?);
                        }
                        has_cur = true;
                    }
                    CV::Function { name, args } if double && pseudo_element.is_none() && name.eq_ignore_ascii_case("slotted") => {
                        // `X::slotted(Y)` matches Y elements assigned to a slot matching X:
                        // X becomes a compound reached through the `Slotted` combinator.
                        let arg = parse_complex(trim(args))?;
                        if arg.compounds.len() != 1 || arg.pseudo_element.is_some() {
                            return None;
                        }
                        if !has_cur {
                            has_cur = true;
                        }
                        flush(&mut cur, &mut has_cur, &mut compounds, &mut combinators, &mut pending)?;
                        pending = Some(Combinator::Slotted);
                        cur = arg.compounds[0].clone();
                        has_cur = true;
                    }
                    CV::Function { name, args } if double && pseudo_element.is_none() && name.eq_ignore_ascii_case("part") => {
                        // `X::part(y)`: like `::slotted()`, but on the way into a shadow tree.
                        let words = args.iter().filter(|a| !a.is_ws());
                        let names: Vec<Atom> = words.map(|a| a.ident().map(Atom::from)).collect::<Option<_>>()?;
                        if names.is_empty() {
                            return None;
                        }
                        has_cur = true;
                        flush(&mut cur, &mut has_cur, &mut compounds, &mut combinators, &mut pending)?;
                        pending = Some(Combinator::Part);
                        cur = Compound { pseudos: vec![Pseudo::Part(names)], ..Default::default() };
                        has_cur = true;
                    }
                    CV::Function { name, .. } if double && pseudo_element.is_none() && name.eq_ignore_ascii_case("highlight") => {
                        pseudo_element = Some(PseudoElement::Other);
                        has_cur = true;
                    }
                    CV::Function { name, args } if !double && pseudo_element.is_none() => {
                        cur.pseudos.push(parse_pseudo_fn(&name.to_ascii_lowercase(), args)?);
                        has_cur = true;
                    }
                    _ => return None,
                }
            }
            _ => return None,
        }
        i += 1;
    }
    if pending.is_some() && !has_cur {
        return None; // trailing combinator
    }
    if has_cur {
        flush(&mut cur, &mut has_cur, &mut compounds, &mut combinators, &mut pending)?;
    } else if pseudo_element.is_some() && compounds.is_empty() {
        compounds.push(Compound::default());
    }
    if compounds.is_empty() {
        return None;
    }
    compounds.reverse();
    combinators.reverse();
    let (compounds, combinators) = (compounds.into(), combinators.into());
    let mut s = Selector { compounds, combinators, specificity: 0, pseudo_element, ancestors: [Ancestors::NO_BIT; 4] };
    s.settle();
    Some(s)
}

fn parse_attr(contents: &[CV]) -> Option<AttrSelector> {
    let toks: Vec<&CV> = contents.iter().filter(|c| !c.is_ws()).collect();
    let CV::Token(Token::Ident(name)) = toks.first()? else { return None };
    let name = Atom::from(name.to_ascii_lowercase());
    if toks.len() == 1 {
        return Some(AttrSelector { name, op: AttrOp::Exists, value: String::new(), case_insensitive: false });
    }
    let (op, mut j) = match (toks.get(1)?, toks.get(2)) {
        (CV::Token(Token::Delim('=')), _) => (AttrOp::Equals, 2),
        (CV::Token(Token::Delim(c)), Some(CV::Token(Token::Delim('=')))) => (
            match c {
                '~' => AttrOp::Includes,
                '|' => AttrOp::DashMatch,
                '^' => AttrOp::Prefix,
                '$' => AttrOp::Suffix,
                '*' => AttrOp::Substring,
                _ => return None,
            },
            3,
        ),
        _ => return None,
    };
    let value = match toks.get(j)? {
        CV::Token(Token::Ident(s) | Token::String(s)) => s.clone(),
        CV::Token(Token::Number(n)) => n.to_string(),
        _ => return None,
    };
    j += 1;
    let case_insensitive = match toks.get(j) {
        None => false,
        Some(CV::Token(Token::Ident(f))) if f.eq_ignore_ascii_case("i") => true,
        Some(CV::Token(Token::Ident(f))) if f.eq_ignore_ascii_case("s") => false,
        _ => return None,
    };
    Some(AttrSelector { name, op, value, case_insensitive })
}

fn parse_pseudo_element(name: &str) -> Option<PseudoElement> {
    Some(match name {
        "before" => PseudoElement::Before,
        "after" => PseudoElement::After,
        "marker" => PseudoElement::Marker,
        "placeholder" | "-webkit-input-placeholder" => PseudoElement::Placeholder,
        "-webkit-details-marker" => PseudoElement::Marker,
        "-webkit-scrollbar" => PseudoElement::Scrollbar,
        "selection" => PseudoElement::Selection,
        "first-line" => PseudoElement::FirstLine,
        "first-letter" => PseudoElement::FirstLetter,
        "backdrop" => PseudoElement::Backdrop,
        "file-selector-button" | "-webkit-file-upload-button" => PseudoElement::FileSelectorButton,
        // (Rules for parts nobody has are valid, and so are the others in their lists.)
        n if n.starts_with("-webkit-") => PseudoElement::Other,
        "spelling-error" | "grammar-error" | "target-text" | "details-content" => PseudoElement::Other,
        _ => return None,
    })
}

fn parse_pseudo_class(name: &str) -> Option<Pseudo> {
    Some(match name {
        "first-child" => Pseudo::FirstChild,
        "last-child" => Pseudo::LastChild,
        "only-child" => Pseudo::OnlyChild,
        "first-of-type" => Pseudo::FirstOfType,
        "last-of-type" => Pseudo::LastOfType,
        "only-of-type" => Pseudo::OnlyOfType,
        "root" => Pseudo::Root,
        "empty" => Pseudo::Empty,
        "link" | "any-link" | "-webkit-any-link" => Pseudo::AnyLink,
        "checked" => Pseudo::Checked,
        "disabled" => Pseudo::Disabled,
        "enabled" => Pseudo::Enabled,
        "hover" => Pseudo::Hover,
        "active" => Pseudo::Active,
        "focus" => Pseudo::Focus,
        "focus-visible" => Pseudo::FocusVisible,
        "focus-within" => Pseudo::FocusWithin,
        "required" => Pseudo::Required,
        "optional" => Pseudo::Optional,
        "read-only" => Pseudo::ReadOnly,
        "read-write" => Pseudo::ReadWrite,
        "host" => Pseudo::Host(None),
        "scope" => Pseudo::Scope,
        "defined" => Pseudo::Defined,
        "placeholder-shown" => Pseudo::PlaceholderShown,
        "open" => Pseudo::Open,
        "fullscreen" | "-webkit-full-screen" => Pseudo::Fullscreen,
        "modal" => Pseudo::Modal,
        "target" => Pseudo::Flagged(flag::TARGET),
        "indeterminate" => Pseudo::Flagged(flag::INDETERMINATE),
        "popover-open" => Pseudo::Flagged(flag::POPOVER),
        "-oxide-current" => Pseudo::Flagged(flag::CURRENT),
        "-oxide-list" => Pseudo::List,
        "valid" => Pseudo::Valid(true),
        "invalid" => Pseudo::Valid(false),
        "user-valid" => Pseudo::UserValid(true),
        "user-invalid" => Pseudo::UserValid(false),
        "in-range" => Pseudo::InRange(true),
        "out-of-range" => Pseudo::InRange(false),
        // Valid but not tracked: never match.
        "visited" | "target-within" | "checked-within" | "default" | "autofill" | "-webkit-autofill" | "playing" | "paused" => {
            Pseudo::Never
        }
        _ => return None,
    })
}

fn parse_pseudo_fn(name: &str, args: &[CV]) -> Option<Pseudo> {
    Some(match name {
        "not" => Pseudo::Not(parse_list(trim(args))?),
        "is" | "matches" | "any" | "-webkit-any" => Pseudo::Is(parse_forgiving(trim(args))),
        "where" => Pseudo::Where(parse_forgiving(trim(args))),
        "nth-child" | "nth-last-child" => {
            let last = name != "nth-child";
            if let Some(at) = args.iter().position(|c| c.ident().is_some_and(|i| i.eq_ignore_ascii_case("of"))) {
                return Some(Pseudo::NthOf { step: parse_nth(&args[..at])?, of: parse_list(trim(&args[at + 1..]))?, last });
            }
            let (a, b) = parse_nth(args)?;
            if last { Pseudo::NthLastChild(a, b) } else { Pseudo::NthChild(a, b) }
        }
        "nth-of-type" => {
            let (a, b) = parse_nth(args)?;
            Pseudo::NthOfType(a, b)
        }
        "nth-last-of-type" => {
            let (a, b) = parse_nth(args)?;
            Pseudo::NthLastOfType(a, b)
        }
        "host" => Pseudo::Host(Some(parse_list(trim(args))?)),
        "has" => Pseudo::Has(parse_relative(args)?),
        "lang" => Pseudo::Lang(
            args.split(|c| matches!(c, CV::Token(Token::Comma)))
                .map(|a| match trim(a) {
                    [CV::Token(Token::Ident(s) | Token::String(s))] => Some(s.to_ascii_lowercase()),
                    _ => None,
                })
                .collect::<Option<_>>()?,
        ),
        "dir" => match trim(args) {
            [CV::Token(Token::Ident(s))] if s.eq_ignore_ascii_case("rtl") => Pseudo::Rtl(true),
            [CV::Token(Token::Ident(s))] if s.eq_ignore_ascii_case("ltr") => Pseudo::Rtl(false),
            _ => Pseudo::Never,
        },
        "host-context" | "state" => Pseudo::Never,
        _ => return None,
    })
}

fn trim(args: &[CV]) -> &[CV] {
    let start = args.iter().position(|c| !c.is_ws()).unwrap_or(args.len());
    let end = args.iter().rposition(|c| !c.is_ws()).map_or(start, |e| e + 1);
    &args[start..end.max(start)]
}

/// Parses `An+B` by serialising the arguments (the token split of `2n-1` is awkward).
pub fn parse_nth(args: &[CV]) -> Option<(i32, i32)> {
    let mut s = String::new();
    args.iter().for_each(|a| a.to_css(&mut s));
    let s: String = s.chars().filter(|c| !c.is_whitespace()).collect::<String>().to_ascii_lowercase();
    match s.as_str() {
        "odd" => return Some((2, 1)),
        "even" => return Some((2, 0)),
        _ => {}
    }
    if s.contains("of") {
        return None;
    }
    match s.find('n') {
        None => Some((0, s.parse().ok()?)),
        Some(n) => {
            let a = match &s[..n] {
                "" | "+" => 1,
                "-" => -1,
                x => x.parse().ok()?,
            };
            let rest = &s[n + 1..];
            let b = if rest.is_empty() { 0 } else { rest.trim_start_matches('+').parse().ok()? };
            Some((a, b))
        }
    }
}

// ---------------------------------------------------------------------------------------
// Matching

fn nth_matches(a: i32, b: i32, index: i32) -> bool {
    // index is 1-based; does index == a*n + b for some n >= 0?
    if a == 0 {
        return index == b;
    }
    let diff = i64::from(index) - i64::from(b);
    diff % i64::from(a) == 0 && diff / i64::from(a) >= 0
}

/// The parent an ancestor combinator steps to: a shadow tree's top elements step to
/// their host (so `:host .x` works); the shadow root stand-in itself is skipped.
pub(crate) fn match_parent(doc: &Document, el: NodeId) -> Option<NodeId> {
    let p = doc.node(el).parent?;
    if let Some(h) = doc.shadow_host(p) {
        return Some(h);
    }
    doc.node(p).is_element().then_some(p)
}

/// How many modal dialogs can be open in front of each other.
pub const MAX_MODALS: usize = 6;

/// Dynamic element state behind `:hover`, `:active`, `:focus`, `:focus-within` and
/// `:focus-visible`. Kept outside the DOM so hovering never mutates the document.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ElementState {
    /// The element under the pointer (it and its ancestors match `:hover`).
    pub hover: Option<NodeId>,
    /// The element being pressed (it and its ancestors match `:active`).
    pub active: Option<NodeId>,
    pub focus: Option<NodeId>,
    /// Whether the focus should be visibly indicated (keyboard focus or a text field).
    pub focus_visible: bool,
    /// The element shown fullscreen (`requestFullscreen`), matching `:fullscreen`.
    pub fullscreen: Option<NodeId>,
    /// The modal dialogs, the last one in front: they are shown over everything else.
    pub modals: [Option<NodeId>; MAX_MODALS],
    /// While matching: what `:scope` is, and the element whose `:has()` is looked at.
    #[serde(skip)]
    pub scope: Option<NodeId>,
    #[serde(skip)]
    pub anchor: Option<NodeId>,
    /// The shadow tree (its root) whose rules these are.
    #[serde(skip)]
    pub tree: Option<NodeId>,
}

impl ElementState {
    pub const NONE: ElementState = ElementState {
        hover: None,
        active: None,
        focus: None,
        focus_visible: false,
        fullscreen: None,
        modals: [None; MAX_MODALS],
        scope: None,
        anchor: None,
        tree: None,
    };

    /// The elements whose state differs between `self` and `other`: the parts of the
    /// hover/active/focus ancestor chains below their common ancestors.
    pub fn changed_elements(&self, other: &ElementState, doc: &Document) -> Vec<NodeId> {
        let mut out = Vec::new();
        let mut chain_diff = |a: Option<NodeId>, b: Option<NodeId>| {
            if a == b {
                return;
            }
            let chain =
                |n: Option<NodeId>| -> Vec<NodeId> { n.map(|n| std::iter::once(n).chain(doc.ancestors(n)).collect()).unwrap_or_default() };
            let (ca, cb) = (chain(a), chain(b));
            out.extend(ca.iter().filter(|n| !cb.contains(n)));
            out.extend(cb.iter().filter(|n| !ca.contains(n)));
        };
        chain_diff(self.hover, other.hover);
        chain_diff(self.active, other.active);
        chain_diff(self.focus, other.focus);
        if self.focus_visible != other.focus_visible {
            out.extend(self.focus.into_iter().chain(other.focus));
        }
        if self.fullscreen != other.fullscreen {
            out.extend(self.fullscreen.into_iter().chain(other.fullscreen));
        }
        if self.modals != other.modals {
            out.extend(self.modals.iter().chain(&other.modals).flatten());
        }
        out.retain(|&n| doc.element(n).is_some());
        out.sort();
        out.dedup();
        out
    }
}

/// How matching part of a selector went.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Match {
    Yes,
    /// Not here: another sibling, or another ancestor, may do.
    TryAnySibling,
    /// Not here nor at any sibling: another ancestor may do.
    TryAnyAncestor,
    /// Nor at any ancestor.
    Never,
}

impl Selector {
    /// Whether the selector matches `el` (pseudo-element selectors never match an element).
    pub fn matches(&self, doc: &Document, el: NodeId) -> bool {
        self.matches_in(doc, &ElementState::NONE, el)
    }

    /// Like [`Selector::matches`], with dynamic element state.
    pub fn matches_in(&self, doc: &Document, state: &ElementState, el: NodeId) -> bool {
        self.pseudo_element.is_none() && self.matches_originating(doc, state, el)
    }

    /// Whether rules with it are applied to anything: those of most pseudo-elements aren't.
    pub fn is_applied(&self) -> bool {
        matches!(
            self.pseudo_element,
            None | Some(
                PseudoElement::Before
                    | PseudoElement::After
                    | PseudoElement::Backdrop
                    | PseudoElement::Placeholder
                    | PseudoElement::Marker
                    | PseudoElement::Scrollbar
            )
        )
    }

    /// Whether an element with these ancestors could match.
    pub fn could_match(&self, around: &Ancestors) -> bool {
        self.ancestors.iter().take_while(|b| **b != Ancestors::NO_BIT).all(|b| around.0[*b as usize / 64] >> (b % 64) & 1 == 1)
    }

    /// Ignores the pseudo-element, for generating `::before`/`::after` boxes later.
    pub fn matches_originating(&self, doc: &Document, state: &ElementState, el: NodeId) -> bool {
        self.match_from(0, doc, state, el) == Match::Yes
    }

    /// Whether any compound uses a dynamic state pseudo-class (`:hover`, `:focus`…).
    pub fn is_state_dependent(&self) -> bool {
        self.compounds.iter().any(|c| c.pseudos.iter().any(pseudo_is_dynamic))
    }

    /// Whether a state change on an element can change whether this selector matches
    /// one of its descendants (`.menu:hover .item`, or state inside `:is()`/`:not()`,
    /// treated conservatively).
    pub fn state_beyond_subject(&self) -> bool {
        self.compounds.iter().enumerate().any(|(i, c)| {
            c.pseudos.iter().any(|p| match p {
                Pseudo::Not(l) | Pseudo::Is(l) | Pseudo::Where(l) | Pseudo::Has(l) | Pseudo::NthOf { of: l, .. } => {
                    l.iter().any(Selector::is_state_dependent)
                }
                _ => i > 0 && pseudo_is_dynamic(p),
            })
        })
    }

    /// Whether a state change can change matches of elements that are not inside of the one
    /// it is on: `:has(:focus)`, `input:focus + label`.
    pub fn state_beyond_subtree(&self) -> bool {
        fn has(p: &Pseudo) -> bool {
            match p {
                Pseudo::Has(l) | Pseudo::NthOf { of: l, .. } => l.iter().any(Selector::is_state_dependent),
                Pseudo::Not(l) | Pseudo::Is(l) | Pseudo::Where(l) => l.iter().any(Selector::state_beyond_subtree),
                _ => false,
            }
        }
        self.compounds.iter().any(|c| c.pseudos.iter().any(has))
            || (1..self.compounds.len()).any(|i| {
                self.compounds[i].pseudos.iter().any(pseudo_is_dynamic) && self.combinators[..i].iter().any(Combinator::is_sibling)
            })
    }

    /// Whether `anchor` has an element this relative selector describes.
    fn matches_from(&self, doc: &Document, state: &ElementState, anchor: NodeId) -> bool {
        let state = &ElementState { anchor: Some(anchor), ..*state };
        let direct = self.compounds.len() == 2;
        let is = |n: NodeId| self.matches_originating(doc, state, n);
        match self.combinators.last() {
            Some(Combinator::Child) if direct => doc.children(anchor).any(is),
            Some(c @ (Combinator::NextSibling | Combinator::SubsequentSibling)) => {
                let next = std::iter::successors(doc.next_element_sibling(anchor), |&s| doc.next_element_sibling(s));
                let only = if *c == Combinator::NextSibling
                    && !self.combinators[..self.combinators.len() - 1].iter().any(Combinator::is_sibling)
                {
                    1
                } else {
                    usize::MAX
                };
                next.take(only).any(|s| is(s) || (!direct && doc.descendants(s).any(is)))
            }
            _ => doc.descendants(anchor).any(is),
        }
    }

    /// Matches the compounds from `idx` on, going outwards from `el`. A failure says from
    /// where trying again can help: without that, `div div div …` on nested `div`s would try
    /// every way to choose ancestors.
    fn match_from(&self, idx: usize, doc: &Document, state: &ElementState, el: NodeId) -> Match {
        if !compound_matches(&self.compounds[idx], doc, state, el) {
            return Match::TryAnySibling;
        }
        if idx + 1 == self.compounds.len() {
            return Match::Yes;
        }
        let combinator = &self.combinators[idx];
        // No element is left on this side: another start among the siblings has none either.
        let none_left = if combinator.is_sibling() { Match::TryAnyAncestor } else { Match::Never };
        let step = |from: NodeId| match combinator {
            // Rules of a shadow tree see no further than its host.
            Combinator::Child | Combinator::Descendant if state.tree.is_some() && doc.shadow_root(from) == state.tree => None,
            Combinator::Child | Combinator::Descendant => match_parent(doc, from)
                .or_else(|| (state.scope == Some(Document::ROOT) && doc.node(from).parent == state.scope).then_some(Document::ROOT)),
            Combinator::Slotted => doc.slots_of(from).find(|&s| state.tree.is_none_or(|root| doc.tree_root(s) == root)),
            Combinator::Part => part_in(doc, from, state.tree).map(|p| p.0),
            Combinator::NextSibling | Combinator::SubsequentSibling => doc.prev_element_sibling(from),
        };
        let mut cur = step(el);
        while let Some(n) = cur {
            let r = self.match_from(idx + 1, doc, state, n);
            match (r, combinator) {
                (Match::Yes, _) => return r,
                (_, Combinator::Slotted | Combinator::Part) => return Match::TryAnyAncestor,
                (Match::Never, _) | (_, Combinator::NextSibling) => return r,
                (_, Combinator::Child) => return Match::TryAnyAncestor,
                (Match::TryAnyAncestor, Combinator::SubsequentSibling) => return r,
                _ => cur = step(n),
            }
        }
        none_left
    }

    /// The rightmost compound, used to bucket rules.
    pub fn subject(&self) -> &Compound {
        &self.compounds[0]
    }
}

/// The names `el`, which is in a shadow tree, has as a part for the styles of `tree` (`None`:
/// the document's), and the host there that shows it.
fn part_in(doc: &Document, el: NodeId, tree: Option<NodeId>) -> Option<(NodeId, Vec<String>)> {
    let words = |s: &str| s.split_ascii_whitespace().map(str::to_string).collect::<Vec<_>>();
    let mut names = words(doc.element(el)?.attr("part")?);
    let mut at = el;
    while !names.is_empty() {
        let root = doc.tree_root(at);
        let host = doc.shadow_host(root)?;
        // (A component's own styles know its parts by `:host::part()`.)
        if at == el && tree == Some(root) {
            return Some((host, names));
        }
        if doc.tree_root(host) == tree.unwrap_or(Document::ROOT) {
            return Some((host, names));
        }
        // `exportparts="inner, inner2: outer"`.
        let shown = doc.element(host)?.attr("exportparts")?;
        let pairs = shown.split(',').map(|p| p.split_once(':').map_or((p.trim(), p.trim()), |(a, b)| (a.trim(), b.trim())));
        names = pairs.filter(|(a, _)| names.iter().any(|n| n == a)).map(|(_, b)| b.to_string()).collect();
        at = host;
    }
    None
}

fn attr_matches(a: &AttrSelector, value: Option<&str>) -> bool {
    let Some(v) = value else { return false };
    let eq = |x: &str, y: &str| if a.case_insensitive { x.eq_ignore_ascii_case(y) } else { x == y };
    let want = a.value.as_str();
    match a.op {
        AttrOp::Exists => true,
        AttrOp::Equals => eq(v, want),
        AttrOp::Includes => !want.is_empty() && v.split_ascii_whitespace().any(|w| eq(w, want)),
        AttrOp::DashMatch => {
            eq(v, want)
                || (v.len() > want.len()
                    && v.is_char_boundary(want.len())
                    && eq(&v[..want.len()], want)
                    && v.as_bytes()[want.len()] == b'-')
        }
        AttrOp::Prefix => !want.is_empty() && v.len() >= want.len() && v.is_char_boundary(want.len()) && eq(&v[..want.len()], want),
        AttrOp::Suffix => {
            !want.is_empty() && v.len() >= want.len() && v.is_char_boundary(v.len() - want.len()) && eq(&v[v.len() - want.len()..], want)
        }
        AttrOp::Substring => {
            !want.is_empty()
                && if a.case_insensitive { v.to_ascii_lowercase().contains(&want.to_ascii_lowercase()) } else { v.contains(want) }
        }
    }
}

fn same_type(doc: &Document, a: NodeId, b: NodeId) -> bool {
    match (doc.element(a), doc.element(b)) {
        (Some(x), Some(y)) => x.name == y.name,
        _ => false,
    }
}

fn index_of(doc: &Document, el: NodeId, from_end: bool, of_type: bool) -> i32 {
    let mut n = 1;
    let mut cur = if from_end { doc.next_element_sibling(el) } else { doc.prev_element_sibling(el) };
    while let Some(s) = cur {
        if !of_type || same_type(doc, s, el) {
            n += 1;
        }
        cur = if from_end { doc.next_element_sibling(s) } else { doc.prev_element_sibling(s) };
    }
    n
}

fn compound_matches(c: &Compound, doc: &Document, state: &ElementState, el: NodeId) -> bool {
    let Some(e) = doc.element(el) else {
        // The page itself, where a scope that nothing starts begins.
        return el == Document::ROOT && state.scope == Some(el) && c.is_scope();
    };
    // From inside its shadow tree a host has nothing to go by, but that a scope begins there.
    let scope = || state.scope == Some(el) && c.is_scope();
    if state.tree.is_some() && doc.shadow_root(el) == state.tree && !c.pseudos.iter().any(Pseudo::is_about_host) && !scope() {
        return false;
    }
    if c.pseudos.iter().any(|p| matches!(p, Pseudo::Host(_)))
        && (!c.attrs.is_empty()
            || c.pseudos.iter().any(|p| matches!(p, Pseudo::NthChild(..) | Pseudo::NthLastChild(..) | Pseudo::NthOf { .. })))
    {
        return false;
    }
    if c.tag.as_ref().is_some_and(|t| *t != e.name) {
        return false;
    }
    if c.id.as_ref().is_some_and(|id| e.id.as_ref() != Some(id)) {
        return false;
    }
    if !c.classes.iter().all(|cl| e.classes.contains(cl)) {
        return false;
    }
    if !c.attrs.iter().all(|a| attr_matches(a, e.attr(&a.name))) {
        return false;
    }
    c.pseudos.iter().all(|p| pseudo_matches(p, doc, state, el))
}

fn pseudo_is_dynamic(p: &Pseudo) -> bool {
    match p {
        Pseudo::Hover
        | Pseudo::Active
        | Pseudo::Focus
        | Pseudo::FocusVisible
        | Pseudo::FocusWithin
        | Pseudo::Fullscreen
        | Pseudo::Modal => true,
        Pseudo::Not(l) | Pseudo::Is(l) | Pseudo::Where(l) | Pseudo::Has(l) | Pseudo::NthOf { of: l, .. } => {
            l.iter().any(Selector::is_state_dependent)
        }
        _ => false,
    }
}

fn is_text_field(e: &oxide_html::ElementData) -> bool {
    match &*e.name {
        "textarea" => true,
        "input" => !matches!(
            e.attr("type").map(str::to_ascii_lowercase).as_deref(),
            Some("checkbox" | "radio" | "submit" | "button" | "reset" | "hidden" | "image" | "file" | "range" | "color")
        ),
        _ => false,
    }
}

fn pseudo_matches(p: &Pseudo, doc: &Document, state: &ElementState, el: NodeId) -> bool {
    let e = doc.element(el).expect("compound_matches checked this is an element");
    match p {
        Pseudo::FirstChild => doc.prev_element_sibling(el).is_none(),
        Pseudo::LastChild => doc.next_element_sibling(el).is_none(),
        Pseudo::OnlyChild => doc.prev_element_sibling(el).is_none() && doc.next_element_sibling(el).is_none(),
        Pseudo::FirstOfType => index_of(doc, el, false, true) == 1,
        Pseudo::LastOfType => index_of(doc, el, true, true) == 1,
        Pseudo::OnlyOfType => index_of(doc, el, false, true) == 1 && index_of(doc, el, true, true) == 1,
        Pseudo::NthChild(a, b) => nth_matches(*a, *b, index_of(doc, el, false, false)),
        Pseudo::NthLastChild(a, b) => nth_matches(*a, *b, index_of(doc, el, true, false)),
        Pseudo::NthOfType(a, b) => nth_matches(*a, *b, index_of(doc, el, false, true)),
        Pseudo::NthLastOfType(a, b) => nth_matches(*a, *b, index_of(doc, el, true, true)),
        Pseudo::NthOf { step, of, last } => {
            let is = |n: NodeId| of.iter().any(|s| s.matches_in(doc, state, n));
            let next = |n: NodeId| if *last { doc.next_element_sibling(n) } else { doc.prev_element_sibling(n) };
            is(el) && nth_matches(step.0, step.1, 1 + std::iter::successors(next(el), |n| next(*n)).filter(|n| is(*n)).count() as i32)
        }
        Pseudo::Root => doc.node(el).parent == Some(Document::ROOT),
        Pseudo::Empty => doc.children(el).all(|c| match &doc.node(c).data {
            NodeData::Text(t) => t.is_empty(),
            NodeData::Comment(_) => true,
            _ => false,
        }),
        Pseudo::AnyLink => matches!(&*e.name, "a" | "area") && e.attr("href").is_some(),
        Pseudo::Checked => doc.matches_checked(el),
        Pseudo::Disabled => is_form_control(&e.name) && is_disabled(doc, el),
        Pseudo::Enabled => is_form_control(&e.name) && !is_disabled(doc, el),
        Pseudo::Hover => state.hover.is_some_and(|h| doc.is_host_including_ancestor(el, h)),
        Pseudo::Active => state.active.is_some_and(|a| doc.is_host_including_ancestor(el, a)),
        Pseudo::Focus => state.focus == Some(el),
        Pseudo::FocusVisible => state.focus == Some(el) && (state.focus_visible || is_text_field(e)),
        Pseudo::FocusWithin => state.focus.is_some_and(|f| doc.is_host_including_ancestor(el, f)),
        Pseudo::Fullscreen => state.fullscreen == Some(el),
        Pseudo::Modal => (state.modals.contains(&Some(el)) && !doc.has_flag(el, flag::POPOVER)) || state.fullscreen == Some(el),
        Pseudo::Host(arg) => {
            let is = doc.shadow_root(el).is_some_and(|r| state.tree.is_none_or(|t| t == r));
            // (What is said of it is about how it looks from outside.)
            let state = &ElementState { tree: None, ..*state };
            is && arg.as_ref().is_none_or(|l| l.iter().any(|s| s.matches_in(doc, state, el)))
        }
        Pseudo::Required => matches!(&*e.name, "input" | "select" | "textarea") && e.attr("required").is_some(),
        Pseudo::Optional => matches!(&*e.name, "input" | "select" | "textarea") && e.attr("required").is_none(),
        Pseudo::ReadWrite => {
            (is_text_field(e) && e.attr("readonly").is_none() && e.attr("disabled").is_none())
                || e.attr("contenteditable").is_some_and(|v| v.is_empty() || v.eq_ignore_ascii_case("true"))
        }
        Pseudo::ReadOnly => !pseudo_matches(&Pseudo::ReadWrite, doc, state, el),
        Pseudo::Not(list) => !list.iter().any(|s| s.matches_in(doc, state, el)),
        Pseudo::Is(list) | Pseudo::Where(list) => list.iter().any(|s| s.matches_in(doc, state, el)),
        Pseudo::Has(list) => list.iter().any(|s| s.matches_from(doc, state, el)),
        Pseudo::Anchor => state.anchor == Some(el),
        Pseudo::Scope | Pseudo::Nest => state.scope.map_or_else(|| doc.node(el).parent == Some(Document::ROOT), |s| s == el),
        Pseudo::Defined => doc.is_defined(&e.name),
        Pseudo::PlaceholderShown => {
            (is_text_field(e) || &*e.name == "textarea") && e.attr("placeholder").is_some_and(|p| !p.is_empty()) && doc.is_blank(el)
        }
        Pseudo::Open => matches!(&*e.name, "details" | "dialog") && e.attr("open").is_some(),
        Pseudo::Lang(wanted) => {
            let of = |n: NodeId| doc.element(n).and_then(|e| e.attr("lang"));
            let Some(lang) = std::iter::once(el).chain(doc.ancestors(el)).find_map(of) else { return false };
            let lang = lang.to_ascii_lowercase();
            wanted
                .iter()
                .any(|w| lang.strip_prefix(w.as_str()).is_some_and(|rest| !w.is_empty() && (rest.is_empty() || rest.starts_with('-'))))
        }
        Pseudo::Rtl(rtl) => {
            let of = |n: NodeId| {
                doc.element(n).and_then(|e| e.attr("dir")).filter(|d| d.eq_ignore_ascii_case("rtl") || d.eq_ignore_ascii_case("ltr"))
            };
            std::iter::once(el).chain(doc.ancestors(el)).find_map(of).is_some_and(|d| d.eq_ignore_ascii_case("rtl")) == *rtl
        }
        // A bar that doesn't say how far it is.
        Pseudo::Flagged(flag::INDETERMINATE) if &*e.name == "progress" => e.attr("value").is_none(),
        Pseudo::Flagged(f) => doc.has_flag(el, *f),
        Pseudo::Valid(yes) => is_judged(doc, el) && doc.has_flag(el, flag::INVALID) != *yes,
        Pseudo::UserValid(yes) => doc.has_flag(el, flag::TRIED) && is_judged(doc, el) && doc.has_flag(el, flag::INVALID) != *yes,
        Pseudo::InRange(yes) => {
            let ranged = ["number", "range", "date", "time", "month", "week", "datetime-local"];
            let limited = e.attr("min").is_some() || e.attr("max").is_some() || &*form::input_type(doc, el).unwrap_or_default() == "range";
            limited
                && form::input_type(doc, el).is_some_and(|t| ranged.contains(&&*t))
                && is_judged(doc, el)
                && doc.has_flag(el, flag::OUT_OF_RANGE) != *yes
        }
        Pseudo::List => form::list_rows(doc, el).is_some(),
        Pseudo::Part(names) => part_in(doc, el, state.tree).is_some_and(|(_, has)| names.iter().all(|n| has.iter().any(|h| **h == **n))),
        Pseudo::Never => false,
    }
}

/// Whether an element's value has to do ("candidate for constraint validation"), or it is
/// a group of such controls.
fn is_judged(doc: &Document, el: NodeId) -> bool {
    let Some(e) = doc.element(el) else { return false };
    let editable = e.attr("readonly").is_none();
    let kind = match &*e.name {
        "form" | "fieldset" => return true,
        "input" => editable && !matches!(&*form::input_type(doc, el).unwrap_or_default(), "hidden" | "button" | "reset"),
        "button" => !e.attr("type").is_some_and(|t| t.eq_ignore_ascii_case("button") || t.eq_ignore_ascii_case("reset")),
        "textarea" => editable,
        "select" => true,
        _ => false,
    };
    kind && !is_disabled(doc, el)
}

/// Whether a control is disabled, by itself or with the group it is in.
pub fn is_disabled(doc: &Document, el: NodeId) -> bool {
    let has = |n: NodeId, name: &str| doc.element(n).is_some_and(|e| &*e.name == name && e.attr("disabled").is_some());
    let Some(e) = doc.element(el) else { return false };
    if e.attr("disabled").is_some() {
        return true;
    }
    if &*e.name == "option" {
        return doc.parent_element(el).is_some_and(|p| has(p, "optgroup"));
    }
    if &*e.name == "optgroup" {
        return false;
    }
    // Its first legend stays usable: that's where the box to turn a fieldset on goes.
    let mut inner = el;
    for up in doc.ancestors(el) {
        let legend = || doc.children(up).find(|&c| doc.element(c).is_some_and(|e| &*e.name == "legend"));
        if has(up, "fieldset") && legend() != Some(inner) {
            return true;
        }
        inner = up;
    }
    false
}

fn is_form_control(name: &str) -> bool {
    matches!(name, "button" | "input" | "select" | "textarea" | "optgroup" | "option" | "fieldset")
}

impl Compound {
    pub fn is_universal(&self) -> bool {
        self.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser::parse_values;

    fn sel(s: &str) -> Selector {
        let mut l = parse_list(&parse_values(s)).unwrap_or_else(|| panic!("invalid selector {s}"));
        l.remove(0)
    }

    fn spec(s: &str) -> (u32, u32, u32) {
        specificity_parts(sel(s).specificity)
    }

    #[test]
    fn specificity() {
        assert_eq!(spec("*"), (0, 0, 0));
        assert_eq!(spec("li"), (0, 0, 1));
        assert_eq!(spec("ul li"), (0, 0, 2));
        assert_eq!(spec("ul ol+li"), (0, 0, 3));
        assert_eq!(spec("h1 + *[rel=up]"), (0, 1, 1));
        assert_eq!(spec("ul ol li.red"), (0, 1, 3));
        assert_eq!(spec("li.red.level"), (0, 2, 1));
        assert_eq!(spec("#x34y"), (1, 0, 0));
        assert_eq!(spec("#s12:not(FOO)"), (1, 0, 1));
        assert_eq!(spec(":is(#a, .b) p"), (1, 0, 1));
        assert_eq!(spec(":where(#a) p"), (0, 0, 1));
        assert_eq!(spec("a::before"), (0, 0, 2));
    }

    #[test]
    fn invalid_selectors() {
        for s in ["", "a >", "> a", "a + + b", ":nope", "a::nope", "::before.x", "[x=]", ":-webkit-unknown"] {
            assert!(parse_list(&parse_values(s)).is_none(), "{s:?} should be invalid");
        }
    }

    #[test]
    fn nth() {
        let p = |s: &str| parse_nth(&parse_values(s));
        assert_eq!(p("odd"), Some((2, 1)));
        assert_eq!(p("2n+1"), Some((2, 1)));
        assert_eq!(p("-n + 3"), Some((-1, 3)));
        assert_eq!(p("3"), Some((0, 3)));
        assert_eq!(p("n"), Some((1, 0)));
        assert!(nth_matches(2, 1, 3) && !nth_matches(2, 1, 4));
        assert!(!nth_matches(-1, i32::MIN, 1));
        assert!(nth_matches(-1, 3, 1) && nth_matches(-1, 3, 3) && !nth_matches(-1, 3, 4));
    }

    #[test]
    fn matching() {
        let doc = oxide_html::parse(
            r#"<div id=main class="a b"><ul><li>1</li><li class=x lang=en-US>2</li><li>3</li></ul><p><a href=/>l</a></p></div>"#,
        );
        let find = |tag: &str, n: usize| doc.elements_by_tag(tag).nth(n).unwrap();
        let li2 = find("li", 1);
        assert!(sel("#main ul > li.x").matches(&doc, li2));
        assert!(sel("li:nth-child(2)").matches(&doc, li2));
        assert!(sel("li + li.x ~ li").matches(&doc, find("li", 2)));
        assert!(sel("[lang|=en]").matches(&doc, li2));
        assert!(sel("div.a.b :not(.x)").matches(&doc, find("li", 0)));
        assert!(!sel("div.a.b :not(.x)").matches(&doc, li2));
        assert!(sel("p > a:any-link").matches(&doc, find("a", 0)));
        assert!(sel(":is(ul, ol) > li:last-child").matches(&doc, find("li", 2)));
        assert!(!sel("li:hover").matches(&doc, li2));
        assert!(sel("html:root").matches(&doc, doc.document_element().unwrap()));
        assert!(!sel("a::before").matches(&doc, find("a", 0)));
        assert!(sel("[href^='/' i]").matches(&doc, find("a", 0)));
    }

    #[test]
    fn has_looks_at_what_is_inside_and_after() {
        let doc = oxide_html::parse(
            "<div id=a class=x><p class=p><b class=q></b></p></div><div id=b class=x><i class=q></i></div><h1 class=n></h1><h2><u class=p></u></h2>",
        );
        let ids = |s: &str| {
            let s = sel(s);
            doc.descendants(Document::ROOT)
                .filter(|&n| s.matches(&doc, n))
                .filter_map(|n| doc.element(n)?.id.as_deref())
                .collect::<Vec<_>>()
                .join("")
        };
        assert_eq!(ids(".x:has(.q)"), "ab");
        assert_eq!(ids(".x:has(> .q)"), "b");
        assert_eq!(ids(".x:has(.p .q)"), "a", "`.p` has to be inside too");
        assert_eq!(ids(".x:has(+ .n)"), "b");
        assert_eq!(ids(".x:has(~ h2 .p)"), "ab");
        assert_eq!(ids(".x:has(+ .n + h2 .p)"), "b");
        assert_eq!(ids(".x:not(:has(.p))"), "b");
        assert_eq!(ids("body:has(h1) .x:has(i, table)"), "b");
        assert_eq!(spec(".x:has(#a, .b)"), (1, 1, 0));
        for s in [":has()", ":has(> )", ":has(a:has(b))", ":has(a::before)", ":has(a, :nope)"] {
            assert!(parse_list(&parse_values(s)).is_none(), "{s} should be invalid");
        }
    }

    #[test]
    fn language_direction_and_odd_values() {
        let doc = oxide_html::parse(
            "<main lang=en-US dir=rtl><p title='a\u{308}-'></p></main><details open></details><x-y></x-y><fieldset disabled><legend><input></legend><button></button></fieldset>",
        );
        let find = |tag: &str| doc.elements_by_tag(tag).next().unwrap();
        for (s, tag, want) in [
            (":lang(fr, en)", "p", true),
            (":lang(e)", "p", false),
            (":dir(rtl)", "p", true),
            (":dir(ltr)", "details", true),
            (":open", "details", true),
            (":disabled", "button", true),
            (":enabled", "input", true),
            (":defined", "p", true),
            (":defined", "x-y", false),
            // The end of the wanted value is inside of a character here.
            ("[title|=ab]", "p", false),
            ("[title|=a\u{308}]", "p", true),
        ] {
            assert_eq!(sel(s).matches(&doc, find(tag)), want, "{s}");
        }
    }
}
