//! Selectors Level 4 subset: type, universal, id, class, attribute (all operators, `i`
//! flag), structural and logical pseudo-classes, pseudo-elements, and all four
//! combinators. Stored right-to-left for matching.

use oxide_html::{Atom, Document, NodeData, NodeId};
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
    /// Recognised but unsupported (`:visited`, `:has()`…): never matches.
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
            s += match p {
                Pseudo::Not(l) | Pseudo::Is(l) => max_spec(l),
                Pseudo::Host(Some(l)) => B + max_spec(l),
                Pseudo::Where(_) => 0,
                _ => B,
            };
        }
        if self.tag.is_some() {
            s += C;
        }
        s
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

/// Forgiving list for `:is()`/`:where()`: invalid entries are skipped.
fn parse_forgiving(input: &[CV]) -> Vec<Selector> {
    input.split(|c| matches!(c, CV::Token(Token::Comma))).filter_map(parse_complex).collect()
}

fn parse_complex(input: &[CV]) -> Option<Selector> {
    let mut compounds: Vec<Compound> = Vec::new();
    let mut combinators: Vec<Combinator> = Vec::new();
    let mut cur = Compound::default();
    let mut has_cur = false;
    let mut pending: Option<Combinator> = None;
    let mut pseudo_element = None;
    let mut slotted = false;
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
            cur.pseudos.shrink_to_fit();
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
            CV::Token(Token::Ident(name)) if !has_cur => {
                cur.tag = Some(Atom::from(name.to_ascii_lowercase()));
                has_cur = true;
            }
            CV::Token(Token::Delim('*')) if !has_cur => has_cur = true,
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
                            if !matches!(lname.as_str(), "hover" | "focus" | "active") {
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
                        slotted = true;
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
    let mut specificity: u32 = compounds.iter().map(Compound::specificity).sum();
    if pseudo_element.is_some() || slotted {
        specificity += C;
    }
    Some(Selector { compounds: compounds.into(), combinators: combinators.into(), specificity, pseudo_element })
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
        "placeholder" => PseudoElement::Placeholder,
        "selection" => PseudoElement::Selection,
        "first-line" => PseudoElement::FirstLine,
        "first-letter" => PseudoElement::FirstLetter,
        "backdrop" => PseudoElement::Backdrop,
        "file-selector-button" => PseudoElement::FileSelectorButton,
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
        "link" | "any-link" => Pseudo::AnyLink,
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
        "fullscreen" | "-webkit-full-screen" => Pseudo::Fullscreen,
        // Valid but not tracked: never match.
        "visited" | "target" | "target-within" | "checked-within" | "invalid" | "valid" | "placeholder-shown" | "default"
        | "indeterminate" | "defined" | "modal" | "open" | "popover-open" | "autofill" | "user-invalid" | "user-valid" | "in-range"
        | "out-of-range" | "playing" | "paused" | "scope" => Pseudo::Never,
        _ => return None,
    })
}

fn parse_pseudo_fn(name: &str, args: &[CV]) -> Option<Pseudo> {
    Some(match name {
        "not" => Pseudo::Not(parse_list(trim(args))?),
        "is" | "matches" | "any" | "-webkit-any" => Pseudo::Is(parse_forgiving(trim(args))),
        "where" => Pseudo::Where(parse_forgiving(trim(args))),
        "nth-child" => {
            let (a, b) = parse_nth(args)?;
            Pseudo::NthChild(a, b)
        }
        "nth-last-child" => {
            let (a, b) = parse_nth(args)?;
            Pseudo::NthLastChild(a, b)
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
        "has" | "lang" | "dir" | "host-context" | "state" => Pseudo::Never,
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
    let diff = index - b;
    diff % a == 0 && diff / a >= 0
}

/// The parent an ancestor combinator steps to: a shadow tree's top elements step to
/// their host (so `:host .x` works); the shadow root stand-in itself is skipped.
fn match_parent(doc: &Document, el: NodeId) -> Option<NodeId> {
    let p = doc.node(el).parent?;
    if let Some(h) = doc.shadow_host(p) {
        return Some(h);
    }
    doc.node(p).is_element().then_some(p)
}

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
}

impl ElementState {
    pub const NONE: ElementState = ElementState { hover: None, active: None, focus: None, focus_visible: false, fullscreen: None };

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
        out.retain(|&n| doc.element(n).is_some());
        out.sort();
        out.dedup();
        out
    }
}

impl Selector {
    /// Whether the selector matches `el` (pseudo-element selectors never match an element).
    pub fn matches(&self, doc: &Document, el: NodeId) -> bool {
        self.matches_in(doc, &ElementState::NONE, el)
    }

    /// Like [`Selector::matches`], with dynamic element state.
    pub fn matches_in(&self, doc: &Document, state: &ElementState, el: NodeId) -> bool {
        self.pseudo_element.is_none() && self.match_from(0, doc, state, el)
    }

    /// Ignores the pseudo-element, for generating `::before`/`::after` boxes later.
    pub fn matches_originating(&self, doc: &Document, state: &ElementState, el: NodeId) -> bool {
        self.match_from(0, doc, state, el)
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
                Pseudo::Not(l) | Pseudo::Is(l) | Pseudo::Where(l) => l.iter().any(Selector::is_state_dependent),
                _ => i > 0 && pseudo_is_dynamic(p),
            })
        })
    }

    fn match_from(&self, idx: usize, doc: &Document, state: &ElementState, el: NodeId) -> bool {
        if !compound_matches(&self.compounds[idx], doc, state, el) {
            return false;
        }
        if idx + 1 == self.compounds.len() {
            return true;
        }
        match self.combinators[idx] {
            Combinator::Child => match_parent(doc, el).is_some_and(|p| self.match_from(idx + 1, doc, state, p)),
            Combinator::Descendant => {
                let mut cur = match_parent(doc, el);
                while let Some(p) = cur {
                    if self.match_from(idx + 1, doc, state, p) {
                        return true;
                    }
                    cur = match_parent(doc, p);
                }
                false
            }
            Combinator::Slotted => doc.assigned_slot(el).is_some_and(|s| self.match_from(idx + 1, doc, state, s)),
            Combinator::NextSibling => doc.prev_element_sibling(el).is_some_and(|s| self.match_from(idx + 1, doc, state, s)),
            Combinator::SubsequentSibling => {
                let mut cur = doc.prev_element_sibling(el);
                while let Some(s) = cur {
                    if self.match_from(idx + 1, doc, state, s) {
                        return true;
                    }
                    cur = doc.prev_element_sibling(s);
                }
                false
            }
        }
    }

    /// The rightmost compound, used to bucket rules.
    pub fn subject(&self) -> &Compound {
        &self.compounds[0]
    }
}

fn attr_matches(a: &AttrSelector, value: Option<&str>) -> bool {
    let Some(v) = value else { return false };
    let eq = |x: &str, y: &str| if a.case_insensitive { x.eq_ignore_ascii_case(y) } else { x == y };
    let want = a.value.as_str();
    match a.op {
        AttrOp::Exists => true,
        AttrOp::Equals => eq(v, want),
        AttrOp::Includes => !want.is_empty() && v.split_ascii_whitespace().any(|w| eq(w, want)),
        AttrOp::DashMatch => eq(v, want) || (v.len() > want.len() && eq(&v[..want.len()], want) && v.as_bytes()[want.len()] == b'-'),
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
    let Some(e) = doc.element(el) else { return false };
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
        Pseudo::Hover | Pseudo::Active | Pseudo::Focus | Pseudo::FocusVisible | Pseudo::FocusWithin | Pseudo::Fullscreen => true,
        Pseudo::Not(l) | Pseudo::Is(l) | Pseudo::Where(l) => l.iter().any(Selector::is_state_dependent),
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
        Pseudo::Root => doc.node(el).parent == Some(Document::ROOT),
        Pseudo::Empty => doc.children(el).all(|c| match &doc.node(c).data {
            NodeData::Text(t) => t.is_empty(),
            NodeData::Comment(_) => true,
            _ => false,
        }),
        Pseudo::AnyLink => matches!(&*e.name, "a" | "area") && e.attr("href").is_some(),
        Pseudo::Checked => doc.matches_checked(el),
        Pseudo::Disabled => is_form_control(&e.name) && e.attr("disabled").is_some(),
        Pseudo::Enabled => is_form_control(&e.name) && e.attr("disabled").is_none(),
        Pseudo::Hover => state.hover.is_some_and(|h| doc.is_host_including_ancestor(el, h)),
        Pseudo::Active => state.active.is_some_and(|a| doc.is_host_including_ancestor(el, a)),
        Pseudo::Focus => state.focus == Some(el),
        Pseudo::FocusVisible => state.focus == Some(el) && (state.focus_visible || is_text_field(e)),
        Pseudo::FocusWithin => state.focus.is_some_and(|f| doc.is_host_including_ancestor(el, f)),
        Pseudo::Fullscreen => state.fullscreen == Some(el),
        Pseudo::Host(arg) => doc.shadow_root(el).is_some() && arg.as_ref().is_none_or(|l| l.iter().any(|s| s.matches_in(doc, state, el))),
        Pseudo::Required => matches!(&*e.name, "input" | "select" | "textarea") && e.attr("required").is_some(),
        Pseudo::Optional => matches!(&*e.name, "input" | "select" | "textarea") && e.attr("required").is_none(),
        Pseudo::ReadWrite => {
            (is_text_field(e) && e.attr("readonly").is_none() && e.attr("disabled").is_none())
                || e.attr("contenteditable").is_some_and(|v| v.is_empty() || v.eq_ignore_ascii_case("true"))
        }
        Pseudo::ReadOnly => !pseudo_matches(&Pseudo::ReadWrite, doc, state, el),
        Pseudo::Not(list) => !list.iter().any(|s| s.matches_in(doc, state, el)),
        Pseudo::Is(list) | Pseudo::Where(list) => list.iter().any(|s| s.matches_in(doc, state, el)),
        Pseudo::Never => false,
    }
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
}
