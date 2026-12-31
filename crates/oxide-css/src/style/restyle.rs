//! Restyling after a change: the same result as [`compute_styles`](super::compute_styles)
//! over the new document, without working out again what the change can't have affected.
//!
//! 1. The old and the new document are compared ([`Document::changes_since`]), as are the
//!    sheets and the element state.
//! 2. [`Features`] say, for each class, id, attribute… that selectors look at, where the
//!    subjects of those selectors can be, seen from the element that has it. The elements
//!    there that could be the subject are marked.
//! 3. From the root down, level by level, marked elements are matched and cascaded again.
//!    If the result is what it was, the change ends there; if inherited values differ, the
//!    children are redone too.
//!
//! With `OXIDE_CHECK_RESTYLE` set, every result is compared with a full cascade.

use std::collections::{HashMap, HashSet};
use std::hash::Hash;

use oxide_html::diff::Changes;
use rayon::prelude::*;

use super::resolve::Resolver;
use super::*;
use crate::selector::{Combinator, Compound, Pseudo};

// ---------------------------------------------------------------------------------------
// What selectors depend on

/// Something about an element that can change.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum Key {
    Class(Atom),
    Id(Atom),
    Attr(Atom),
    /// Its place among its siblings, and who they are.
    Place,
    /// Whether there's anything in it.
    Empty,
    /// `:hover`, `:focus`…
    State,
    Checked,
    /// `:target`, `:invalid`… (`oxide_html::checked::flag`).
    Flags,
    Defined,
    /// Any change to the tree (for `:has()`).
    Tree,
}

/// Where a selector's subject can be, seen from the element something changed about. Each
/// includes the ones before.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
enum Reach {
    Itself,
    /// In it, shadow trees included.
    Inside,
    /// Among its siblings, or in one of them.
    Siblings,
    Anywhere,
}

/// What an element needs to have to be a selector's subject.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum Subject {
    Id(Atom),
    Class(Atom),
    Attr(Atom),
    Tag(Atom),
    Any,
}

impl Subject {
    fn of(c: &Compound) -> Self {
        if let Some(id) = &c.id {
            Subject::Id(id.clone())
        } else if let Some(class) = c.classes.first() {
            Subject::Class(class.clone())
        } else if let Some(a) = c.attrs.first() {
            Subject::Attr(a.name.clone())
        } else if let Some(tag) = &c.tag {
            Subject::Tag(tag.clone())
        } else if c.pseudos.iter().any(|p| matches!(p, Pseudo::Part(_))) {
            Subject::Attr("part".into())
        } else {
            Subject::Any
        }
    }

    /// All that an element needs to have to match `c`, as far as this can say it.
    fn all_of(c: &Compound) -> Vec<Self> {
        let named = c.id.iter().cloned().map(Subject::Id).chain(c.tag.iter().cloned().map(Subject::Tag));
        named.chain(c.classes.iter().cloned().map(Subject::Class)).chain(c.attrs.iter().map(|a| Subject::Attr(a.name.clone()))).collect()
    }

    fn is(&self, e: &oxide_html::ElementData) -> bool {
        match self {
            Subject::Id(id) => e.id.as_ref() == Some(id),
            Subject::Class(c) => e.classes.contains(c),
            Subject::Attr(a) => e.attr(a).is_some(),
            Subject::Tag(t) => e.name == *t,
            Subject::Any => true,
        }
    }
}

/// For everything the selectors of a sheet look at: whom a change of it can affect. An
/// element whose own classes or attributes changed is restyled anyway, so that alone isn't
/// listed.
#[derive(Debug, Default)]
struct Features(HashMap<Key, HashSet<Affected>>);

/// Whom a change can affect: subjects within `reach` of the changed element, or (`has`) of
/// an element whose `:has()` it is about.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct Affected {
    has: Option<Holder>,
    reach: Reach,
    subject: Subject,
}

/// An element with a `:has()`, seen from what that looks at: around it, or (`beside`)
/// among the siblings of one around it.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct Holder {
    is: Vec<Subject>,
    beside: bool,
}

/// Whether an argument of `:has()` looks at siblings.
fn looks_beside(s: &Selector) -> bool {
    let nested = |p: &Pseudo| match p {
        Pseudo::NthOf { .. } => true,
        Pseudo::Not(l) | Pseudo::Is(l) | Pseudo::Where(l) | Pseudo::Has(l) | Pseudo::Host(Some(l)) => l.iter().any(looks_beside),
        _ => false,
    };
    s.combinators.iter().any(Combinator::is_sibling) || s.compounds.iter().any(|c| c.pseudos.iter().any(nested))
}

impl Features {
    fn of(rules: &[Rule]) -> Self {
        let mut out = Features::default();
        out.add_rules(rules);
        out
    }

    fn add_rules(&mut self, rules: &[Rule]) {
        for r in rules {
            match r {
                Rule::Style(r) => {
                    for s in &r.selectors {
                        let subject = Subject::of(s.subject());
                        self.add(s, Reach::Itself, &subject, None);
                        // Where the scope begins and ends is around it.
                        for around in crate::scope::selectors(r.within.as_deref()) {
                            self.add(around, Reach::Inside, &subject, None);
                        }
                    }
                }
                r => self.add_rules(r.inside()),
            }
        }
    }

    fn note(&mut self, key: Key, reach: Reach, subject: &Subject, has: Option<&Holder>) {
        let always = matches!(key, Key::Class(_) | Key::Id(_) | Key::Attr(_));
        // (Nobody says which elements these are about.)
        let nowhere = matches!(key, Key::Checked | Key::Defined);
        if has.is_some() || reach > Reach::Itself || !always {
            let reach = if nowhere { Reach::Anywhere } else { reach };
            let has = has.filter(|_| reach < Reach::Anywhere).cloned();
            self.0.entry(key).or_default().insert(Affected { has, reach, subject: subject.clone() });
        }
    }

    /// `reach`: from the subject of `s` (which may be an argument of `:is()`) to that of
    /// the whole selector. Within a `:has()`: from the element that `has` it.
    fn add(&mut self, s: &Selector, mut reach: Reach, subject: &Subject, has: Option<&Holder>) {
        for (i, c) in s.compounds.iter().enumerate() {
            if has.is_none()
                && let Some(how) = i.checked_sub(1).map(|j| s.combinators[j])
            {
                reach = reach.max(match how {
                    Combinator::Descendant | Combinator::Child | Combinator::Part => Reach::Inside,
                    Combinator::NextSibling | Combinator::SubsequentSibling => Reach::Siblings,
                    Combinator::Slotted => Reach::Anywhere,
                });
            }
            // The one on the right of a `+` or `~`: another place can give it a match.
            if s.combinators.get(i).is_some_and(Combinator::is_sibling) {
                self.note(Key::Place, reach, subject, has);
            }
            self.add_compound(c, reach, subject, has);
        }
    }

    fn add_compound(&mut self, c: &Compound, reach: Reach, subject: &Subject, has: Option<&Holder>) {
        for class in &c.classes {
            self.note(Key::Class(class.clone()), reach, subject, has);
        }
        if let Some(id) = &c.id {
            self.note(Key::Id(id.clone()), reach, subject, has);
        }
        for a in &c.attrs {
            self.note(Key::Attr(a.name.clone()), reach, subject, has);
        }
        // In a `:has()`, what is around the element that has it.
        let inside = if has.is_some() { Reach::Anywhere } else { reach.max(Reach::Inside) };
        for p in &c.pseudos {
            let mut attrs = |names: &[&str], reach| names.iter().for_each(|n| self.note(Key::Attr(Atom::from(*n)), reach, subject, has));
            match p {
                Pseudo::FirstChild
                | Pseudo::LastChild
                | Pseudo::OnlyChild
                | Pseudo::FirstOfType
                | Pseudo::LastOfType
                | Pseudo::OnlyOfType
                | Pseudo::NthChild(..)
                | Pseudo::NthLastChild(..)
                | Pseudo::NthOfType(..)
                | Pseudo::NthLastOfType(..) => self.note(Key::Place, reach, subject, has),
                Pseudo::Empty => self.note(Key::Empty, reach, subject, has),
                Pseudo::Hover | Pseudo::Active | Pseudo::Focus | Pseudo::FocusWithin | Pseudo::Fullscreen => {
                    self.note(Key::State, reach, subject, has)
                }
                Pseudo::Modal => {
                    self.note(Key::Flags, reach, subject, has);
                    self.note(Key::State, reach, subject, has);
                }
                // Text fields always show their focus.
                Pseudo::FocusVisible => {
                    attrs(&["type"], reach);
                    self.note(Key::State, reach, subject, has);
                }
                Pseudo::AnyLink => attrs(&["href"], reach),
                Pseudo::Required | Pseudo::Optional => attrs(&["required"], reach),
                Pseudo::ReadOnly | Pseudo::ReadWrite => attrs(&["type", "readonly", "disabled", "contenteditable"], reach),
                // Also of the group a control is in.
                Pseudo::Disabled | Pseudo::Enabled => attrs(&["disabled"], inside),
                Pseudo::Lang(_) => attrs(&["lang"], inside),
                Pseudo::Rtl(_) => attrs(&["dir"], inside),
                Pseudo::Open => attrs(&["open"], reach),
                Pseudo::PlaceholderShown => attrs(&["placeholder", "value", "type"], reach),
                // Which option a drop-down shows depends on all of them.
                Pseudo::Checked => self.note(Key::Checked, reach, subject, has),
                Pseudo::Flagged(_) => {
                    attrs(&["value"], reach);
                    self.note(Key::Flags, reach, subject, has);
                }
                Pseudo::Valid(_) | Pseudo::UserValid(_) | Pseudo::InRange(_) => {
                    attrs(&["type", "readonly", "min", "max"], reach);
                    attrs(&["disabled"], inside);
                    self.note(Key::Flags, reach, subject, has);
                }
                Pseudo::List => attrs(&["multiple", "size"], reach),
                Pseudo::Defined => self.note(Key::Defined, reach, subject, has),
                Pseudo::Not(l) | Pseudo::Is(l) | Pseudo::Where(l) | Pseudo::Host(Some(l)) => {
                    for s in l {
                        // In a `:has()`, this can look at what is around the element that has it.
                        let around = has.is_some() && !s.combinators.is_empty();
                        self.add(s, if around { Reach::Anywhere } else { reach }, subject, has);
                    }
                }
                // One sibling's change moves the others.
                Pseudo::NthOf { of, .. } => {
                    let reach = if has.is_some() { Reach::Anywhere } else { reach.max(Reach::Siblings) };
                    self.note(Key::Place, reach, subject, has);
                    of.iter().for_each(|s| self.add(s, reach, subject, has));
                }
                Pseudo::Has(l) => {
                    let holder = Holder { is: Subject::all_of(c), beside: l.iter().any(looks_beside) };
                    let has = has.unwrap_or(&holder);
                    self.note(Key::Tree, reach, subject, Some(has));
                    l.iter().for_each(|s| self.add(s, reach, subject, Some(has)));
                }
                Pseudo::Part(_) => attrs(&["exportparts"], Reach::Inside),
                // These never change for an element that stays where it is.
                Pseudo::Root | Pseudo::Host(None) | Pseudo::Anchor | Pseudo::Scope | Pseudo::Nest | Pseudo::Never => {}
            }
        }
    }
}

// ---------------------------------------------------------------------------------------
// Marking

/// The element itself is to be matched and cascaded again.
const SELF: u8 = 1;
/// And everything in it.
const ALL: u8 = 2;
/// Something in it is marked.
const PATH: u8 = 4;

struct Marker<'a> {
    doc: &'a Document,
    features: &'a [Arc<Features>],
    marks: Vec<u8>,
    marked: usize,
    /// Nodes looked at: past some point, styling everything is quicker.
    work: usize,
    /// Hosts whose slots have been marked as leading somewhere.
    slots_on_path: HashSet<NodeId>,
}

impl Marker<'_> {
    fn mark(&mut self, n: NodeId, how: u8) {
        let m = &mut self.marks[n.index()];
        if *m & how == how {
            return;
        }
        self.marked += usize::from(*m & (SELF | ALL) == 0);
        *m |= how;
        self.mark_path(n);
    }

    /// Makes the walk from the root come by `n`.
    fn mark_path(&mut self, n: NodeId) {
        let mut at = n;
        while let Some(up) = self.doc.node(at).parent.or_else(|| self.doc.shadow_host(at)) {
            // What is in a host shows where its slots are.
            if self.doc.shadow_root(up).is_some_and(|r| r != at)
                && let Some(root) = self.doc.shadow_root(up).filter(|_| self.slots_on_path.insert(up))
            {
                let is_slot = |&s: &NodeId| self.doc.element(s).is_some_and(|e| &*e.name == "slot");
                let slots: Vec<NodeId> = self.doc.descendants(root).filter(is_slot).collect();
                for s in slots {
                    self.marks[s.index()] |= PATH;
                    self.mark_path(s);
                }
            }
            if self.marks[up.index()] & PATH != 0 {
                break;
            }
            self.marks[up.index()] |= PATH;
            at = up;
        }
    }

    /// Everything in `top`, shadow trees included.
    fn inside(&self, top: NodeId, mut each: impl FnMut(NodeId)) {
        let mut trees = vec![top];
        while let Some(t) = trees.pop() {
            trees.extend(self.doc.shadow_root(t));
            for n in self.doc.descendants(t) {
                each(n);
                if self.doc.has_shadow_roots() {
                    trees.extend(self.doc.shadow_root(n));
                }
            }
        }
    }

    /// Marks the elements that `keys`, which changed about each of `elements`, can affect.
    fn affected(&mut self, elements: &[NodeId], keys: &[Key]) {
        let mut wanted: [HashSet<&Subject>; 4] = Default::default();
        let mut holders: HashMap<&Holder, [HashSet<&Subject>; 4]> = HashMap::new();
        let features = self.features;
        for a in features.iter().flat_map(|f| keys.iter().filter_map(|k| f.0.get(k)).flatten()) {
            let wanted = match &a.has {
                Some(h) => holders.entry(h).or_default(),
                None => &mut wanted,
            };
            wanted[a.reach as usize].insert(&a.subject);
        }
        self.mark_wanted(elements, &wanted);
        if holders.is_empty() {
            return;
        }
        let doc = self.doc;
        let up = |n: NodeId| doc.node(n).parent.or_else(|| doc.shadow_host(n));
        // What is around the elements, from the outside in.
        let (mut seen, mut around) = (HashSet::new(), Vec::new());
        for &e in elements {
            let start = around.len();
            around.extend(std::iter::successors(Some(e), |n| up(*n)).take_while(|n| seen.insert(*n)));
            around[start..].reverse();
        }
        if holders.keys().any(|h| h.beside) {
            let beside: Vec<NodeId> = around.iter().flat_map(|&n| doc.children(n)).filter(|n| !seen.contains(n)).collect();
            around.extend(beside);
        }
        self.work += around.len();
        // The subjects looked for in each of them, and so in what is inside.
        let mut looked: HashMap<NodeId, HashSet<&Subject>> = HashMap::new();
        for n in around {
            let mut wanted: [HashSet<&Subject>; 4] = Default::default();
            if let Some(e) = doc.element(n) {
                let holds = |h: &Holder| (h.beside || seen.contains(&n)) && h.is.iter().all(|s| s.is(e));
                for (_, all) in holders.iter().filter(|(h, _)| holds(h)) {
                    wanted.iter_mut().zip(all).for_each(|(to, from)| to.extend(from));
                }
            }
            let mut inside = up(n).and_then(|p| looked.get(&p)).cloned().unwrap_or_default();
            wanted[Reach::Inside as usize].retain(|s| !inside.contains(s));
            inside.extend(&wanted[Reach::Inside as usize]);
            looked.insert(n, inside);
            self.mark_wanted(&[n], &wanted);
        }
    }

    /// Marks the subjects `wanted` (by [`Reach`]) from `elements`.
    fn mark_wanted(&mut self, elements: &[NodeId], wanted: &[HashSet<&Subject>; 4]) {
        if wanted.iter().all(HashSet::is_empty) {
            return;
        }
        let doc = self.doc;
        let is = |n: NodeId, who: &HashSet<&Subject>| is_one_of(doc, n, who);
        let [itself, inside, siblings, anywhere] = wanted;
        let mut found = Vec::new();
        let mut work = elements.len();
        let mut look = |top: NodeId, who: &HashSet<&Subject>| {
            if !who.is_empty() {
                self.inside(top, |n| {
                    work += 1;
                    if is(n, who) {
                        found.push(n);
                    }
                });
            }
        };
        let mut parents = HashSet::new();
        for &e in elements {
            look(e, inside);
            if let Some(p) = doc.node(e).parent.filter(|p| !siblings.is_empty() && parents.insert(*p)) {
                look(p, siblings);
            }
        }
        look(Document::ROOT, anywhere);
        let own = [itself, inside, siblings];
        found.extend(elements.iter().filter(|e| own.iter().any(|who| is(**e, who))));
        self.work += work;
        found.into_iter().for_each(|n| self.mark(n, SELF));
    }
}

fn is_one_of(doc: &Document, n: NodeId, who: &HashSet<&Subject>) -> bool {
    doc.element(n).is_some_and(|e| {
        who.contains(&Subject::Any)
            || who.contains(&Subject::Tag(e.name.clone()))
            || e.id.as_ref().is_some_and(|id| who.contains(&Subject::Id(id.clone())))
            || e.classes.iter().any(|c| who.contains(&Subject::Class(c.clone())))
            || e.attrs.iter().any(|a| who.contains(&Subject::Attr(a.name.clone())))
    })
}

/// Attributes of a table that style its cells (see [`presentational_hints`]).
const TABLE_ATTRS: [&str; 2] = ["cellpadding", "border"];

/// The names of the attributes that differ.
fn changed_attributes(old: &oxide_html::ElementData, new: &oxide_html::ElementData) -> Vec<Atom> {
    let one_way = |a: &oxide_html::ElementData, b: &oxide_html::ElementData| {
        a.attrs.iter().filter(|x| b.attr(&x.name) != Some(x.value.as_str())).map(|x| x.name.clone()).collect::<Vec<_>>()
    };
    let mut names = one_way(old, new);
    names.extend(one_way(new, old));
    names
}

/// `node` and what it is in, up to the document, shadow hosts included.
fn chain(doc: &Document, node: Option<NodeId>) -> HashSet<NodeId> {
    let known = node.filter(|n| n.index() < doc.len());
    std::iter::successors(known, |&n| doc.node(n).parent.or_else(|| doc.shadow_host(n))).collect()
}

/// The elements whose state differs.
fn state_changes(old_doc: &Document, old: &ElementState, doc: &Document, new: &ElementState) -> Vec<NodeId> {
    let mut out: HashSet<NodeId> = HashSet::new();
    for (a, b) in [(old.hover, new.hover), (old.active, new.active), (old.focus, new.focus)] {
        out.extend(chain(old_doc, a).symmetric_difference(&chain(doc, b)));
    }
    if old.focus_visible != new.focus_visible {
        out.extend(old.focus.iter().chain(&new.focus));
    }
    if old.focus != new.focus {
        out.extend(old.focus.iter().chain(&new.focus));
    }
    if old.fullscreen != new.fullscreen {
        out.extend(old.fullscreen.iter().chain(&new.fullscreen));
    }
    if old.modals != new.modals {
        out.extend(old.modals.iter().chain(&new.modals).flatten());
    }
    let mut out: Vec<NodeId> = out.into_iter().filter(|n| doc.get_element(*n).is_some()).collect();
    out.sort_unstable();
    out
}

/// Which slot each child of `host` is shown in, and the slots that show their own content.
fn slotting(doc: &Document, host: NodeId) -> (HashMap<NodeId, NodeId>, HashSet<NodeId>) {
    let (mut assigned, mut unused) = (HashMap::new(), HashSet::new());
    if let Some(root) = doc.shadow_root(host) {
        for s in doc.descendants(root).filter(|&s| doc.element(s).is_some_and(|e| &*e.name == "slot")) {
            let nodes = doc.assigned_nodes(s);
            if nodes.is_empty() {
                unused.insert(s);
            }
            assigned.extend(nodes.into_iter().map(|n| (n, s)));
        }
    }
    (assigned, unused)
}

/// The sheets only one of the two lists has: those taken away, and those added. `None`: the ones they share are in another
/// order.
fn sheet_changes<'a>(old: &'a [Stylesheet], new: &'a [Stylesheet]) -> Option<[Vec<&'a Stylesheet>; 2]> {
    let same = Stylesheet::is_same;
    let start = old.iter().zip(new).take_while(|(a, b)| same(a, b)).count();
    let end = old[start..].iter().rev().zip(new[start..].iter().rev()).take_while(|(a, b)| same(a, b)).count();
    let (old, new) = (&old[start..old.len() - end], &new[start..new.len() - end]);
    let (mut removed, mut added) = (Vec::new(), Vec::new());
    let mut rest = new.iter();
    for o in old {
        // Up to its place in the new list, everything is new.
        if new.iter().any(|n| same(o, n)) {
            loop {
                match rest.next() {
                    Some(n) if same(o, n) => break,
                    Some(n) => added.push(n),
                    None => return None,
                }
            }
        } else {
            removed.push(o);
        }
    }
    added.extend(rest);
    Some([removed, added])
}

// ---------------------------------------------------------------------------------------
// Restyling

/// Restyles a page as it changes. What it keeps in between (rules by what they look for)
/// is only there to save work: the result depends on the arguments alone.
#[derive(Default)]
pub struct Restyler {
    index: Option<Resolver>,
    /// By the rules they are of.
    features: HashMap<usize, (Arc<Vec<Rule>>, Arc<Features>)>,
    /// How many elements the last call gave another style.
    pub changed: usize,
    /// How large containers are, for the styles to come ([`crate::container`]).
    pub sizes: Arc<Sizes>,
    /// For [`Restyler::settle`]: the sheets it was last asked about, and what they ask.
    queries: Option<(Arc<Vec<Stylesheet>>, Arc<ShadowSheets>, Asked)>,
}

/// What some sheets want to know about containers.
#[derive(Default)]
struct Asked {
    conditions: Vec<Arc<Within>>,
    units: bool,
}

impl Asked {
    fn by(sheets: &[Stylesheet], shadow: &ShadowSheets) -> Self {
        fn walk(rules: &[Rule], seen: &mut HashSet<*const Within>, out: &mut Vec<Arc<Within>>) {
            for r in rules {
                if let Rule::Style(s) = r {
                    let all = std::iter::successors(s.within.as_ref(), |w| w.outer.as_ref());
                    out.extend(all.take_while(|w| seen.insert(Arc::as_ptr(w))).cloned());
                }
                walk(r.inside(), seen, out);
            }
        }
        let all = || sheets.iter().chain(shadow.iter().flat_map(|(_, l)| l.iter().map(|s| &**s)));
        let (mut conditions, mut seen) = (Vec::new(), HashSet::new());
        let mut done = HashSet::new();
        for s in all().filter(|s| done.insert(Arc::as_ptr(&s.rules))) {
            walk(&s.rules, &mut seen, &mut conditions);
        }
        Asked { conditions, units: crate::dependence::uses_container_units(all()) }
    }

    fn queries(&self) -> impl Iterator<Item = &container::ContainerQuery> {
        self.conditions.iter().filter_map(|w| if let Condition::Container(q) = &w.rule { Some(q) } else { None })
    }
}

impl Restyler {
    /// The styles of `doc`, given those (`old`) of an earlier state of it (`old_doc`).
    /// Elements whose style is still the same keep their old `Arc`.
    pub fn restyle(&mut self, old_doc: &Document, old: &Styles, doc: &Document, author: &[&Stylesheet], ctx: &StyleContext) -> Styles {
        static CHECK: OnceLock<bool> = OnceLock::new();
        self.prepare(doc, author, ctx);
        let mut index = self.index.take().expect("just made");
        index.sizes = self.sizes.clone();
        let changed = self.update(&index, old_doc, old, doc, ctx);
        let mut styles = changed.unwrap_or_else(|| {
            self.changed = doc.len();
            index.styles(doc, ctx.state)
        });
        styles.sheets = index.sheets.clone();
        styles.shadow = index.shadow.clone();
        self.index = Some(index);
        if *CHECK.get_or_init(|| std::env::var_os("OXIDE_CHECK_RESTYLE").is_some())
            && let Some(d) = difference(doc, &styles, &{
                let sheets = author.iter().map(|s| (*s).clone()).collect();
                let mut whole = Resolver::new(doc, sheets, ctx.media);
                whole.sizes = self.sizes.clone();
                whole.styles(doc, ctx.state)
            })
        {
            eprintln!("oxide: a restyle differs from a full cascade: {d}");
            debug_assert!(false, "a restyle differs from a full cascade: {d}");
        }
        styles
    }

    /// The styles of `doc` from nothing.
    pub fn style(&mut self, doc: &Document, author: &[&Stylesheet], ctx: &StyleContext) -> Styles {
        self.prepare(doc, author, ctx);
        self.changed = doc.len();
        let index = self.index.as_mut().expect("just made");
        index.sizes = self.sizes.clone();
        index.styles(doc, ctx.state)
    }

    /// The styles of `doc` now that a layout with the styles `old` has shown how large the
    /// containers in it are. `None`: it makes no difference, and the layout is right.
    pub fn settle(&mut self, doc: &Document, old: &Styles, found: &[(NodeId, (f32, f32))]) -> Option<Styles> {
        if found.is_empty() {
            return None;
        }
        let known = self.queries.as_ref().is_some_and(|(s, h, _)| Arc::ptr_eq(s, &old.sheets) && Arc::ptr_eq(h, &old.shadow));
        if !known {
            self.queries = Some((old.sheets.clone(), old.shadow.clone(), Asked::by(&old.sheets, &old.shadow)));
        }
        let asked = &self.queries.as_ref().expect("just made").2;
        let root_font_size = doc.document_element().and_then(|r| old.get(r)).map_or(16.0, |s| s.rem());
        // (A `style` attribute can have the units too.)
        let inline = |n: NodeId| {
            doc.descendants(n).any(|n| doc.element(n).and_then(|e| e.attr("style")).is_some_and(crate::dependence::mentions_container_unit))
        };
        let units = asked.units || found.iter().any(|(n, _)| inline(*n));
        let mut sizes: Option<Sizes> = None;
        for (n, size) in found {
            let Some(c) = old.get(*n).and_then(|s| s.containers.as_ref()).filter(|c| c.node == *n) else { continue };
            let around = Around { containers: &c.outer, custom: &c.custom, root_font_size, media: &old.media };
            if let Some(new) = container::settled(c, *size, asked.queries(), units, &around) {
                sizes.get_or_insert_with(|| (*old.sizes).clone()).insert(*n, new);
            }
        }
        self.sizes = Arc::new(sizes?);
        let (sheets, ctx) = (old.sheets.clone(), StyleContext { media: old.media, state: old.state });
        let refs: Vec<&Stylesheet> = sheets.iter().collect();
        Some(self.restyle(doc, old, doc, &refs, &ctx))
    }

    /// Makes `index` one of these sheets.
    fn prepare(&mut self, doc: &Document, author: &[&Stylesheet], ctx: &StyleContext) {
        let shadow = shadow_sheets(doc);
        if let Some(r) = &mut self.index
            && r.has_doctype == doc.has_doctype
            && r.sheets.len() == author.len()
            && r.sheets.iter().zip(author).all(|(a, b)| a.is_same(b))
            && same_shadow_sheets(&r.shadow, &shadow)
            && (r.media == ctx.media || {
                let all = || author.iter().copied().chain(shadow.iter().flat_map(|(_, l)| l.iter().map(|s| &**s)));
                let sheets: Vec<&Stylesheet> = all().collect();
                crate::dependence::media_results(&sheets, &r.media) == crate::dependence::media_results(&sheets, &ctx.media)
            })
        {
            r.media = ctx.media;
            return;
        }
        let sheets = author.iter().map(|s| (*s).clone()).collect();
        self.index = Some(Resolver::over(doc, Arc::new(sheets), Arc::new(shadow), ctx.media));
    }

    /// The features of every sheet, from the last time where they are the same.
    fn features(&mut self, index: &Resolver) -> Vec<Arc<Features>> {
        let ua = user_agent_sheets();
        let shadow = index.shadow.iter().flat_map(|(_, l)| l.iter().map(|s| &**s));
        let mut last = std::mem::take(&mut self.features);
        for s in ua.into_iter().chain(index.sheets.iter()).chain(shadow) {
            let key = Arc::as_ptr(&s.rules) as usize;
            self.features
                .entry(key)
                .or_insert_with(|| last.remove(&key).unwrap_or_else(|| (s.rules.clone(), Arc::new(Features::of(&s.rules)))));
        }
        self.features.values().map(|(_, f)| f.clone()).filter(|f| !f.0.is_empty()).collect()
    }

    /// `None`: everything has to be styled.
    fn update(&mut self, index: &Resolver, old_doc: &Document, old: &Styles, doc: &Document, ctx: &StyleContext) -> Option<Styles> {
        if old.media != ctx.media || *old.unset != *index.unset {
            return None;
        }
        let changes = doc.changes_since(old_doc)?;
        let scheme = |d: &Document| d.document_element().and_then(|r| meta_color_scheme(d, r).map(str::to_owned));
        if scheme(old_doc) != scheme(doc) {
            return None;
        }
        let [removed, added] = match Arc::ptr_eq(&old.sheets, &index.sheets) {
            true => Default::default(),
            false => sheet_changes(&old.sheets, &index.sheets)?,
        };
        let mut styles = old.clone();
        styles.styles.resize(doc.len(), None);
        styles.state = ctx.state;
        styles.sizes = index.sizes.clone();
        styles.unset = index.unset.clone();
        let features = self.features(index);
        let mut m = Marker { doc, features: &features, marks: vec![0; doc.len()], marked: 0, work: 0, slots_on_path: HashSet::new() };
        // (Looking at a node takes far less than styling it.)
        let limit = doc.len() * 6 + 1000;
        mark_document_changes(&mut m, &changes, old_doc, &mut styles, limit)?;
        // State. (Modal dialogs are styled further after the cascade, so always redone.)
        for n in old.state.modals.iter().chain(&ctx.state.modals).flatten().filter(|n| n.index() < doc.len()) {
            m.mark(*n, SELF);
        }
        // (An element that moves takes its state along, out of what it was in.)
        if old.state != ctx.state || !changes.children.is_empty() {
            m.affected(&state_changes(old_doc, &old.state, doc, &ctx.state), &[Key::State]);
        }
        if !Arc::ptr_eq(&old.sizes, &index.sizes) {
            let differs = |n: &&NodeId| n.index() < doc.len() && old.sizes.get(n) != index.sizes.get(n);
            let all: Vec<NodeId> = old.sizes.keys().chain(index.sizes.keys()).filter(differs).copied().collect();
            // (What is in it follows, if its new style is another.)
            all.into_iter().filter(|n| doc.element(*n).is_some()).for_each(|n| m.mark(n, SELF));
        }
        mark_shadow_sheet_changes(&mut m, &old.shadow, &index.shadow);
        // (What a removed sheet matched, it matched as things were.)
        mark_matches(&mut m, &removed, old_doc, &StyleContext { state: old.state, ..*ctx });
        mark_matches(&mut m, &added, doc, ctx);
        // Most of the page: the full cascade does it in parallel.
        if m.work > limit || m.marked * 2 > old.element_count() + 64 {
            return None;
        }
        let (marks, any) = (m.marks, m.marked > 0);
        self.changed = 0;
        if any {
            let room = AtomicUsize::new(old.room);
            self.changed = cascade_levels(doc, index, ctx, Some((&marks, old)), &mut styles, &room)?;
            styles.room = room.into_inner();
            // What replaced values took isn't given back here: count again now and then.
            if styles.room < MAX_CUSTOM / 4 && styles.room < old.room {
                return None;
            }
        }
        let sheets: Vec<&Stylesheet> = index.sheets.iter().collect();
        style_top_layer(doc, &sheets, ctx, &index.shadow, &mut styles);
        for n in ctx.state.modals.iter().flatten().filter(|n| n.index() < old.styles.len()) {
            if let (Some(a), Some(b)) = (&old.styles[n.index()], &mut styles.styles[n.index()])
                && a == b
            {
                *b = a.clone();
            }
            if let (Some(a), Some(b)) = (old.backdrop.get(n), styles.backdrop.get_mut(n))
                && a == b
            {
                *b = a.clone();
            }
        }
        Some(styles)
    }
}

fn same_shadow_sheets(a: &ShadowSheets, b: &ShadowSheets) -> bool {
    let same = |(x, y): (&Arc<Stylesheet>, &Arc<Stylesheet>)| Arc::ptr_eq(x, y);
    a.len() == b.len() && a.iter().zip(b).all(|((r, x), (s, y))| r == s && x.len() == y.len() && x.iter().zip(y).all(same))
}

/// Marks what the changes to the document affect, and drops the styles of what is no
/// longer where it was.
fn mark_document_changes(m: &mut Marker<'_>, changes: &Changes, old_doc: &Document, styles: &mut Styles, limit: usize) -> Option<()> {
    let doc = m.doc;
    let shadows = doc.has_shadow_roots();
    let forget = |m: &mut Marker<'_>, styles: &mut Styles, top: NodeId| {
        let mut tops = vec![top];
        while let Some(top) = tops.pop() {
            let mut all = vec![top];
            m.inside(top, |n| all.push(n));
            m.work += all.len();
            for n in all {
                if styles.styles[n.index()].take().is_some() {
                    styles.before.remove(&n);
                    styles.after.remove(&n);
                    // What a slot showed goes with it.
                    if shadows && doc.element(n).is_some_and(|e| &*e.name == "slot") {
                        tops.extend(old_doc.assigned_nodes(n).into_iter().filter(|&c| doc.element(c).is_some()));
                    }
                }
            }
        }
    };
    for &n in &changes.moved {
        // (New nodes have no styles to drop.)
        if n.index() < old_doc.len() {
            forget(m, styles, n);
        }
        m.mark(n, ALL);
    }
    for &h in &changes.hosts {
        forget(m, styles, h);
        m.mark(h, SELF | ALL);
    }
    let mut shadow_hosts = HashSet::new();
    // The hosts whose slots a change to `n` can be about.
    let around = |n: NodeId| doc.shadow_root(n).map(|_| n).into_iter().chain(doc.shadow_host(doc.tree_root(n)));
    for &n in &changes.attrs {
        let (Some(a), Some(b)) = (old_doc.element(n), doc.element(n)) else { continue };
        m.mark(n, SELF);
        let mut keys: Vec<Key> = Vec::new();
        let names = changed_attributes(a, b);
        if a.classes != b.classes {
            let only = |x: &oxide_html::ElementData, y: &oxide_html::ElementData| {
                x.classes.iter().filter(|c| !y.classes.contains(c)).cloned().map(Key::Class).collect::<Vec<_>>()
            };
            keys.extend(only(a, b));
            keys.extend(only(b, a));
        }
        if a.id != b.id {
            keys.extend(a.id.iter().chain(&b.id).cloned().map(Key::Id));
        }
        if names.iter().any(|n| matches!(&**n, "checked" | "selected" | "multiple" | "size" | "disabled")) {
            keys.push(Key::Checked);
        }
        if &*b.name == "table" && names.iter().any(|n| TABLE_ATTRS.contains(&&**n)) {
            let cells: Vec<NodeId> =
                doc.descendants(n).filter(|&c| doc.element(c).is_some_and(|e| matches!(&*e.name, "td" | "th"))).collect();
            m.work += cells.len();
            cells.into_iter().for_each(|c| m.mark(c, SELF));
        }
        if shadows {
            if names.iter().any(|a| &**a == "slot") {
                shadow_hosts.extend(doc.node(n).parent.filter(|p| doc.shadow_root(*p).is_some()));
            }
            if &*b.name == "slot" {
                shadow_hosts.extend(around(n));
            }
        }
        keys.extend(names.into_iter().map(Key::Attr));
        m.affected(&[n], &keys);
        if m.work > limit {
            return None;
        }
    }
    for &p in &changes.children {
        let elements: Vec<NodeId> = doc.children(p).filter(|&c| doc.element(c).is_some()).collect();
        m.affected(&elements, &[Key::Place]);
        if shadows {
            shadow_hosts.extend(around(p));
        }
        let mut keys = vec![Key::Empty];
        match doc.element(p).map(|e| &*e.name) {
            // Its first legend stays usable.
            Some("fieldset") => keys.push(Key::Attr("disabled".into())),
            Some("select" | "optgroup") => keys.push(Key::Checked),
            Some("textarea") => keys.push(Key::Attr("value".into())),
            _ => {}
        }
        m.affected(&[p], &keys);
        if m.work > limit {
            return None;
        }
    }
    for p in changes.texts.iter().filter_map(|t| doc.node(*t).parent) {
        let is_textarea = doc.element(p).is_some_and(|e| &*e.name == "textarea");
        let keys = [Key::Empty, Key::Attr("value".into())];
        m.affected(&[p], if is_textarea { &keys } else { &keys[..1] });
    }
    if !changes.children.is_empty() {
        m.affected(&changes.children, &[Key::Tree]);
    }
    if !changes.checked.is_empty() {
        m.affected(&[], &[Key::Checked]);
    }
    if !changes.blank.is_empty() {
        let blank: Vec<NodeId> = changes.blank.iter().copied().filter(|n| doc.get_element(*n).is_some()).collect();
        m.affected(&blank, &[Key::Attr("value".into())]);
        blank.iter().for_each(|&n| m.mark(n, SELF));
    }
    if !changes.flags.is_empty() {
        let flagged: Vec<NodeId> = changes.flags.iter().copied().filter(|n| doc.get_element(*n).is_some()).collect();
        // Whether a drop-down shows an option.
        if flagged.iter().any(|n| doc.element(*n).is_some_and(|e| &*e.name == "select")) {
            m.affected(&[], &[Key::Checked]);
        }
        m.affected(&flagged, &[Key::Flags]);
    }
    if changes.defined {
        m.affected(&[], &[Key::Defined]);
    }
    // Who is shown in which slot.
    for h in shadow_hosts {
        let ((was, was_unused), (now, now_unused)) = (slotting(old_doc_or(doc, old_doc, h), h), slotting(doc, h));
        for c in doc.children(h).filter(|c| doc.element(*c).is_some() && was.get(c) != now.get(c)).collect::<Vec<_>>() {
            forget(m, styles, c);
            m.mark(c, ALL);
        }
        for s in was_unused.symmetric_difference(&now_unused).filter(|s| doc.get_element(**s).is_some()) {
            for c in doc.children(*s).filter(|c| doc.element(*c).is_some()).collect::<Vec<_>>() {
                forget(m, styles, c);
                m.mark(c, ALL);
            }
        }
        m.work += now.len() + was.len();
        if m.work > limit {
            return None;
        }
    }
    Some(())
}

/// `old` if it had `n`.
fn old_doc_or<'a>(new: &'a Document, old: &'a Document, n: NodeId) -> &'a Document {
    if n.index() < old.len() { old } else { new }
}

/// Whether `n` can be styled by rules of the trees around its own.
fn is_part(doc: &Document, n: NodeId) -> bool {
    doc.element(n).is_some_and(|e| e.attr("part").is_some())
}

/// A shadow tree's sheets style what is in it, its host, and what is slotted into it.
fn mark_shadow_sheet_changes(m: &mut Marker<'_>, old: &ShadowSheets, new: &ShadowSheets) {
    if same_shadow_sheets(old, new) {
        return;
    }
    let doc = m.doc;
    let was: HashMap<NodeId, &Vec<Arc<Stylesheet>>> = old.iter().map(|(r, l)| (*r, l)).collect();
    for (root, list) in new {
        let same = |l: &&Vec<Arc<Stylesheet>>| l.len() == list.len() && l.iter().zip(list).all(|(a, b)| Arc::ptr_eq(a, b));
        if was.get(root).is_some_and(same) {
            continue;
        }
        let Some(host) = doc.shadow_host(*root) else { continue };
        let mut all: Vec<NodeId> = std::iter::once(host).chain(doc.children(host)).chain(doc.descendants(*root)).collect();
        // (And what the hosts in it show of theirs.)
        m.inside(*root, |n| all.extend(is_part(doc, n).then_some(n)));
        // (And into the slots that are given to it.)
        let mut given: Vec<NodeId> = doc.children(host).collect();
        while let Some(n) = given.pop() {
            let nodes = doc.assigned_nodes(n);
            all.extend(&nodes);
            given.extend(nodes);
        }
        m.work += all.len();
        all.into_iter().filter(|&n| doc.element(n).is_some()).for_each(|n| m.mark(n, SELF));
    }
}

/// Marks the elements that rules of these sheets match in `doc`.
fn mark_matches(m: &mut Marker<'_>, sheets: &[&Stylesheet], doc: &Document, ctx: &StyleContext) {
    let indexes = PSEUDOS.map(|pseudo| {
        let mut index = RuleIndex { pseudo, ..Default::default() };
        let mut order = 0;
        for s in sheets.iter().filter(|s| s.applies(&ctx.media)) {
            index.add_sheet(s, Origin::Author, ctx, &mut order);
        }
        index
    });
    if indexes.iter().all(|i| i.count == 0) {
        return;
    }
    // (These sheets reach only parts in shadow trees.)
    let mut all: Vec<NodeId> = doc.descendants(Document::ROOT).collect();
    for root in doc.shadow_hosts().filter_map(|h| doc.shadow_root(h)) {
        all.extend(doc.descendants(root).filter(|n| is_part(doc, *n)));
    }
    let hit = |n: &NodeId| {
        let mut found = SmallVec::new();
        indexes.iter().any(|i| {
            i.candidates(doc, &ctx.state, *n, &Ancestors::UNKNOWN, &mut found);
            !found.is_empty()
        })
    };
    let hits: Vec<NodeId> = all.into_par_iter().with_min_len(256).filter(hit).collect();
    hits.into_iter().for_each(|n| m.mark(n, SELF));
}

/// Whether children inherit something else than they did.
fn inherited_differs(a: &ComputedStyle, b: &ComputedStyle) -> bool {
    a.depth != b.depth
        || a.visibility != b.visibility
        || a.pointer_events != b.pointer_events
        || a.user_select != b.user_select
        || a.fill != b.fill
        || a.text_look != b.text_look
        || a.font_absolute != b.font_absolute
        || a.cursor != b.cursor
        || a.color != b.color
        || a.color_scheme != b.color_scheme
        || a.zoom != b.zoom
        || a.dark != b.dark
        || a.font_family != b.font_family
        || a.font_size != b.font_size
        || a.font_weight != b.font_weight
        || a.font_style != b.font_style
        || a.line_height != b.line_height
        || a.text_align != b.text_align
        || a.text_transform != b.text_transform
        || a.text_indent != b.text_indent
        || a.white_space != b.white_space
        || a.overflow_wrap != b.overflow_wrap
        || a.wrap_anywhere != b.wrap_anywhere
        || a.text_balance != b.text_balance
        || a.word_break_all != b.word_break_all
        || a.letters != b.letters
        || a.letter_spacing != b.letter_spacing
        || a.word_spacing != b.word_spacing
        || a.list_style_type != b.list_style_type
        || a.list_style_position != b.list_style_position
        || a.border_spacing != b.border_spacing
        || a.border_collapse != b.border_collapse
        || a.caption_bottom != b.caption_bottom
        || a.custom != b.custom
        || a.containers != b.containers
}

/// Which children to redo after their parent.
#[derive(Clone, Copy, PartialEq)]
enum Children {
    Marked,
    /// Also those that took a value from it that isn't usually inherited.
    Inheriting,
    All,
    /// With everything in them.
    Everything,
}

struct Todo {
    id: NodeId,
    parent: Option<NodeId>,
    around: Ancestors,
    redo: bool,
    all: bool,
}

/// Styles every element.
pub(super) fn style_all(doc: &Document, index: &Resolver, ctx: &StyleContext) -> Styles {
    let mut styles = Styles {
        styles: vec![None; doc.len()],
        before: HashMap::new(),
        after: HashMap::new(),
        backdrop: HashMap::new(),
        state: ctx.state,
        rules_indexed: index.scopes.doc[0].count,
        selectors_matched: 0,
        media: ctx.media,
        sheets: index.sheets.clone(),
        shadow: index.shadow.clone(),
        room: 0,
        unset: index.unset.clone(),
        sizes: index.sizes.clone(),
    };
    let room = AtomicUsize::new(MAX_CUSTOM);
    cascade_levels(doc, index, ctx, None, &mut styles, &room);
    styles.room = room.into_inner();
    styles
}

/// Styles elements level by level: all, or (`from`) only the marked ones and those that a
/// new style of theirs affects, given the old styles. Returns how many got another style;
/// `None`: everything has to be redone.
fn cascade_levels(
    doc: &Document,
    index: &Resolver,
    ctx: &StyleContext,
    from: Option<(&[u8], &Styles)>,
    styles: &mut Styles,
    room: &AtomicUsize,
) -> Option<usize> {
    let initial = index.initial(ctx);
    let old = from.map(|(_, old)| old);
    let mark_of = |n: NodeId| from.map_or(ALL, |(marks, _)| marks[n.index()]);
    let mut root_font_size = doc.document_element().and_then(|r| old?.get(r)).map_or(16.0, |s| s.rem());
    let mut level: Vec<Todo> = Vec::new();
    let mut next: Vec<Todo> = Vec::new();
    let mut count = 0;
    style_children(doc, Document::ROOT, |id| {
        let mark = mark_of(id);
        let redo = mark & (SELF | ALL) != 0;
        if mark != 0 {
            level.push(Todo { id, parent: None, around: Ancestors::NONE, redo, all: mark & ALL != 0 });
        }
    });
    while !level.is_empty() {
        let cascade = |found: &mut SmallVec<_>, t: &Todo| {
            if !t.redo {
                return None;
            }
            let parent = match t.parent {
                Some(p) => styles.styles[p.index()].as_ref(),
                None => Some(&initial),
            };
            let parent = parent.filter(|s| s.depth < MAX_DEPTH)?;
            let m = match_element(doc, &index.scopes, &ctx.state, (t.id, &t.around), found)?;
            let is_root = doc.node(t.id).parent == Some(Document::ROOT);
            Some(cascade_element(m, (t.id, &index.sizes), parent, is_root, root_font_size, ctx, room))
        };
        let results: Vec<Option<ElementStyles>> = if level.iter().filter(|t| t.redo).take(33).count() > 32 {
            level.par_iter().with_min_len(8).map_init(SmallVec::new, cascade).collect()
        } else {
            let mut found = SmallVec::new();
            level.iter().map(|t| cascade(&mut found, t)).collect()
        };
        next.clear();
        for (t, new) in level.iter().zip(results) {
            let i = t.id.index();
            let was = old.and_then(|o| o.get_arc(t.id));
            let mut children = if t.all { Children::Everything } else { Children::Marked };
            if t.redo {
                // The same style keeps its `Arc`, for whoever compares.
                let keep = |old: Option<&Arc<ComputedStyle>>, new: ComputedStyle| match old {
                    Some(o) if **o == new => o.clone(),
                    _ => Arc::new(new),
                };
                let mut changed = false;
                match new {
                    Some(mut new) => {
                        if doc.node(t.id).parent == Some(Document::ROOT) && new.own.font_size != root_font_size {
                            root_font_size = new.own.rem();
                            if from.is_some() {
                                return None;
                            }
                        }
                        styles.selectors_matched += new.rules;
                        if let Some(o) = was
                            && !Arc::ptr_eq(&o.custom, &new.own.custom)
                            && o.custom == new.own.custom
                        {
                            new.own.custom = o.custom.clone();
                        }
                        for (map, was, now) in [
                            (&mut styles.before, old.map(|o| &o.before), new.before),
                            (&mut styles.after, old.map(|o| &o.after), new.after),
                        ] {
                            match now {
                                Some(s) => {
                                    let was = was.and_then(|w| w.get(&t.id));
                                    let s = keep(was, s);
                                    changed |= !was.is_some_and(|w| Arc::ptr_eq(w, &s));
                                    map.insert(t.id, s);
                                }
                                None => changed |= map.remove(&t.id).is_some(),
                            }
                        }
                        let new = keep(was, new.own);
                        changed |= !was.is_some_and(|w| Arc::ptr_eq(w, &new));
                        if !t.all {
                            children = match was {
                                None => Children::Everything,
                                Some(o) if Arc::ptr_eq(o, &new) => Children::Marked,
                                Some(o) if inherited_differs(o, &new) || o.holds_items != new.holds_items => Children::All,
                                Some(_) => Children::Inheriting,
                            };
                        }
                        styles.styles[i] = Some(new);
                    }
                    None => {
                        // Too deep now, and so is everything in it.
                        styles.styles[i] = None;
                        styles.before.remove(&t.id);
                        styles.after.remove(&t.id);
                        children = Children::Everything;
                        changed = true;
                    }
                }
                count += usize::from(changed);
            }
            if children == Children::Marked && mark_of(t.id) & PATH == 0 {
                continue;
            }
            let around = doc.element(t.id).map_or(t.around, |e| t.around.and(e));
            style_children(doc, t.id, |id| {
                let mark = mark_of(id);
                let all = children == Children::Everything || mark & ALL != 0;
                let redo = all
                    || mark & SELF != 0
                    || children == Children::All
                    || (children == Children::Inheriting && styles.styles[id.index()].as_ref().is_some_and(|s| s.inherits_more));
                if redo || mark != 0 {
                    next.push(Todo { id, parent: Some(t.id), around, redo, all });
                }
            });
        }
        std::mem::swap(&mut level, &mut next);
    }
    Some(count)
}

/// The first difference between two sets of styles for `doc`.
pub fn difference(doc: &Document, a: &Styles, b: &Styles) -> Option<String> {
    let name = |n: NodeId| match doc.element(n) {
        Some(e) => format!("<{} id={:?} class={:?}> ({})", e.name, e.id, e.classes, n.0),
        None => format!("node {}", n.0),
    };
    let tell = |what: &str, n: NodeId, x: Option<&Arc<ComputedStyle>>, y: Option<&Arc<ComputedStyle>>| {
        if x == y {
            return None;
        }
        let (Some(x), Some(y)) = (x, y) else {
            return Some(format!("{what} of {}: has a style: {} / {}", name(n), x.is_some(), y.is_some()));
        };
        let (x, y) = (format!("{x:#?}"), format!("{y:#?}"));
        // The context before the first line that differs names the field.
        let at = x.lines().zip(y.lines()).position(|(x, y)| x != y)?;
        let lines = |s: &str| s.lines().skip(at.saturating_sub(3)).take(5).map(str::trim).collect::<Vec<_>>().join(" ");
        Some(format!("{what} of {}: {} / {}", name(n), lines(&x), lines(&y)))
    };
    (0..doc.len() as u32).map(NodeId).find_map(|n| {
        tell("style", n, a.get_arc(n), b.get_arc(n))
            .or_else(|| tell("::before", n, a.before(n), b.before(n)))
            .or_else(|| tell("::after", n, a.after(n), b.after(n)))
            .or_else(|| tell("::backdrop", n, a.backdrop(n), b.backdrop(n)))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Rng(u64);

    impl Rng {
        fn below(&mut self, n: usize) -> usize {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 % n.max(1) as u64) as usize
        }
        fn pick<'a>(&mut self, of: &[&'a str]) -> &'a str {
            of[self.below(of.len())]
        }
    }

    const TAGS: &[&str] = &[
        "div", "span", "p", "ul", "li", "a", "b", "table", "tr", "td", "input", "fieldset", "legend", "select", "option", "textarea", "x-y",
    ];
    const CLASSES: &[&str] = &["a", "b", "c", "d", "e"];

    fn html(r: &mut Rng, depth: usize) -> String {
        let tag = r.pick(TAGS);
        let mut s = format!("<{tag}");
        attributes(r).into_iter().for_each(|(n, v)| s += &format!(" {n}=\"{v}\""));
        s += ">";
        for _ in 0..r.below(5 - depth.min(4)) {
            s += &if r.below(4) == 0 { "text ".to_string() } else { html(r, depth + 1) };
        }
        s + &format!("</{tag}>")
    }

    fn attributes(r: &mut Rng) -> Vec<(&'static str, String)> {
        (0..r.below(3))
            .map(|_| match r.below(16) {
                0..8 => ("class", format!("{} {}", r.pick(CLASSES), r.pick(CLASSES))),
                8 => ("id", r.pick(&["i", "j"]).to_string()),
                9 => (
                    "style",
                    r.pick(&[
                        "color: red",
                        "--v: 9px",
                        "display: flex",
                        "display: contents",
                        "font-size: 30px",
                        "zoom: 2",
                        "display: inherit",
                        "",
                    ])
                    .to_string(),
                ),
                10 => (
                    r.pick(&[
                        "disabled", "checked", "selected", "required", "readonly", "open", "href", "popover", "inert", "multiple", "min",
                    ]),
                    String::new(),
                ),
                11 => ("lang", r.pick(&["en", "pt-BR"]).to_string()),
                12 => ("data-x", r.pick(&["1", "2"]).to_string()),
                13 => ("dir", r.pick(&["rtl", "ltr"]).to_string()),
                14 => (r.pick(&["cellpadding", "border", "width", "align"]), r.pick(&["3", "center"]).to_string()),
                _ if r.below(2) == 0 => (r.pick(&["part", "part", "exportparts"]), r.pick(&["p", "q", "p q", "p, q", "p: q"]).to_string()),
                _ => (r.pick(&["slot", "name"]), r.pick(&["s", "t"]).to_string()),
            })
            .collect()
    }

    /// A random selector, of about everything they can say.
    fn selector(r: &mut Rng, depth: usize) -> String {
        let mut s = String::new();
        for i in 0..1 + r.below(3) {
            if i > 0 {
                s += r.pick(&[" ", " ", " ", " > ", " + ", " ~ "]);
            }
            s += r.pick(&["", "", "*", "div", "span", "li", "input", "option"]);
            for _ in 0..1 + r.below(2) {
                let inner = if depth < 2 { selector(r, depth + 1) } else { ".a".into() };
                s += &match r.below(12) {
                    0..5 => format!(".{}", r.pick(CLASSES)),
                    5 => format!("#{}", r.pick(&["i", "j"])),
                    6 => r.pick(&["[data-x]", "[data-x='1']", "[class~=a]", "[disabled]"]).to_string(),
                    7 => format!(
                        ":{}",
                        r.pick(&[
                            "first-child",
                            "last-child",
                            "only-child",
                            "first-of-type",
                            "nth-child(2n+1)",
                            "nth-last-child(2)",
                            "nth-of-type(2)",
                            "empty"
                        ])
                    ),
                    8 => format!(
                        ":{}",
                        r.pick(&[
                            "checked",
                            "valid",
                            "invalid",
                            "user-invalid",
                            "target",
                            "indeterminate",
                            "out-of-range",
                            "popover-open",
                            "modal",
                            "-oxide-list",
                            "disabled",
                            "enabled",
                            "required",
                            "read-only",
                            "placeholder-shown",
                            "open",
                            "any-link",
                            "defined",
                            "lang(en)",
                            "dir(rtl)"
                        ])
                    ),
                    9 => format!(":{}", r.pick(&["hover", "focus", "focus-within", "active", "focus-visible", "fullscreen", "modal"])),
                    10 => format!(":{}({inner})", r.pick(&["not", "is", "where"])),
                    _ if depth == 0 => format!(":has({}{inner})", r.pick(&["", "> ", "+ ", "~ "])),
                    _ => format!(":nth-child({} of {inner})", r.pick(&["2", "2n+1"])),
                };
            }
        }
        s
    }

    fn css(r: &mut Rng, shadow: bool) -> String {
        let mut s = String::new();
        for _ in 0..1 + r.below(6) {
            let selector = match r.below(6) {
                0 if shadow => r
                    .pick(&[":host", ":host(.a)", ":host(:hover) .b", ":host .c", "::slotted(.a)", ".a::slotted(*)", "slot", "::part(p)"])
                    .to_string(),
                1 => selector(r, 0) + r.pick(&["::part(p)", "::part(q)", "::part(p q)", "::part(p):hover", "::part(q)::before"]),
                _ => selector(r, 0) + r.pick(&["", "", "", "::before", "::after", "::backdrop"]),
            };
            let value = r.below(30);
            let body = match r.below(14) {
                0 => format!("color: rgb({value}, 0, 0)"),
                1 => format!("width: {value}px"),
                2 if r.below(4) == 0 => "zoom: 150%".into(),
                2 => format!("font-size: {value}px"),
                3 => "width: 2em; font-size: 110%".into(),
                4 => format!("--v: {value}px"),
                5 => "margin-left: var(--v); --w: var(--v)".into(),
                6 => "margin: inherit; display: inherit".into(),
                7 => "display: flex".into(),
                8 => "display: none".into(),
                9 => "content: 'x'; color: inherit".into(),
                10 => "content: 'y'; position: absolute".into(),
                11 => "font: bold 2rem/1.5 serif".into(),
                12 => "float: left; border: 1px solid".into(),
                _ => format!("padding: {value}px !important; opacity: 0.5"),
            };
            s += &format!("{selector} {{ {body} }}\n");
        }
        for _ in 0..r.below(3) {
            let around = match r.below(9) {
                0 => format!("@media (min-width: {}px)", r.pick(&["10", "99999"])),
                1 => format!("@layer {}", r.pick(&["one", "two", "one.in", ""])),
                2 => format!("@scope ({})", selector(r, 1)),
                3 => format!("@scope ({}) to ({})", selector(r, 1), selector(r, 1)),
                4 | 5 => format!("@container {} (width > {}px)", r.pick(&["", "", "a"]), r.below(40)),
                6 => "@container style(--v: 9px)".into(),
                _ => continue,
            };
            s = format!("{around} {{ {s} }}");
        }
        if r.below(3) == 0 {
            s += r.pick(&[
                "@property --v { syntax: '*'; inherits: false; initial-value: 3px }",
                "@layer two, one; .a { container-type: inline-size }",
                ".b { container: a / size; width: 50cqw }",
                "div { container-type: size; font-size: 10cqh }",
                "li { all: revert-layer; color: revert }",
            ]);
        }
        s
    }

    fn sheet(r: &mut Rng) -> (String, Stylesheet) {
        let css = css(r, false);
        let parsed = parse_stylesheet(&css);
        (css, parsed)
    }

    fn change(r: &mut Rng, doc: &mut Document, state: &mut ElementState, sheets: &mut Vec<(String, Stylesheet)>) {
        let elements: Vec<NodeId> =
            (1..doc.len() as u32).map(NodeId).filter(|&n| doc.element(n).is_some() && &*doc.element(n).unwrap().name != "html").collect();
        let any = |r: &mut Rng| elements[r.below(elements.len())];
        let n = any(r);
        match r.below(26) {
            0..6 => {
                for (name, value) in attributes(r) {
                    doc.set_attr(n, name, &value);
                }
            }
            6..8 => {
                let name =
                    r.pick(&["class", "id", "style", "disabled", "slot", "name", "lang", "cellpadding", "open", "part", "exportparts"]);
                doc.remove_attr(n, name);
            }
            8..11 => {
                let (parent, before) = (any(r), any(r));
                let before = Some(before).filter(|b| doc.node(*b).parent == Some(parent));
                doc.insert_before(parent, n, before);
            }
            11 => doc.detach(n),
            12..14 if doc.len() < 3000 => {
                let new = (0..r.below(3)).map(|_| html(r, 2)).collect::<String>();
                doc.set_inner_html(n, &new);
            }
            14 => doc.set_text_content(n, r.pick(&["", "x"])),
            15 => doc.set_checked(n, Some(r.below(2) == 0)),
            16 => drop(doc.set_blank(n, r.below(2) == 0)),
            22 | 23 => drop(doc.set_flag(n, 1 << r.below(9), r.below(3) > 0)),
            17 if r.below(4) == 0 => doc.define("x-y"),
            18 if r.below(2) == 0 => {
                let name = &doc.element(n).unwrap().name;
                if matches!(&**name, "div" | "p" | "span" | "x-y") && doc.node(n).parent.is_some() {
                    let root = doc.attach_shadow(n);
                    let css = css(r, true);
                    let inner = format!("<style>{css}</style>{}<slot name=s>{}</slot><slot class=a></slot>", html(r, 3), html(r, 3));
                    doc.set_inner_html(root, &inner);
                }
            }
            19 => sheets.insert(r.below(sheets.len() + 1), sheet(r)),
            20 if !sheets.is_empty() => drop(sheets.remove(r.below(sheets.len()))),
            21 => state.modals[0] = (r.below(2) == 0).then_some(n),
            _ => {
                let n = (r.below(4) > 0).then_some(n);
                match r.below(4) {
                    0 => state.focus = n,
                    1 => state.active = n,
                    2 => state.fullscreen = n.filter(|_| r.below(2) == 0),
                    _ => state.hover = n,
                }
                state.focus_visible = r.below(2) == 0;
            }
        }
    }

    /// Whatever changes, restyling gives what styling everything would.
    #[test]
    fn a_new_input_type_can_show_its_focus_to_what_is_beside_it() {
        let mut doc = oxide_html::parse("<!doctype html><input id=i type=checkbox><p>beside</p>");
        let find =
            |d: &Document, tag: &str| d.descendants(Document::ROOT).find(|&n| d.element(n).is_some_and(|e| &*e.name == tag)).unwrap();
        let (input, p) = (find(&doc, "input"), find(&doc, "p"));
        let sheet = crate::parse_stylesheet("input:focus-visible + p { color: rgb(255, 0, 0) }");
        let ctx = StyleContext { state: ElementState { focus: Some(input), ..Default::default() }, ..Default::default() };
        let mut restyler = Restyler::default();
        let styles = restyler.style(&doc, &[&sheet], &ctx);
        let old = doc.clone();
        doc.set_attr(input, "type", "text");
        let new = restyler.restyle(&old, &styles, &doc, &[&sheet], &ctx);
        assert_eq!(new.get(p).unwrap().color, crate::values::Rgba::rgb(0xff0000));
    }

    #[test]
    fn restyling_is_like_styling_everything() {
        let run = |seed: u64| {
            let mut r = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15).wrapping_add(1));
            let body: String = (0..6).map(|_| html(&mut r, 0)).collect();
            let mut doc = oxide_html::parse(&format!("<!doctype html><html><body>{body}</body></html>"));
            let mut sheets: Vec<_> = (0..3).map(|_| sheet(&mut r)).collect();
            let mut state = ElementState::NONE;
            let mut restyler = Restyler::default();
            let author: Vec<&Stylesheet> = sheets.iter().map(|(_, s)| s).collect();
            let mut styles = compute_styles(&doc, &author, &StyleContext::default());
            let (mut redone, mut total) = (0, 0);
            for step in 0..60 {
                let old = doc.clone();
                let mut said = Vec::new();
                for _ in 0..1 + r.below(2) {
                    change(&mut r, &mut doc, &mut state, &mut sheets);
                    said.push(doc.changes_since(&old));
                }
                let author: Vec<&Stylesheet> = sheets.iter().map(|(_, s)| s).collect();
                let ctx = StyleContext { state, ..Default::default() };
                if r.below(3) == 0 {
                    let some = (1..doc.len() as u32).map(NodeId).filter(|_| r.below(4) == 0).collect::<Vec<_>>();
                    restyler.sizes = Arc::new(some.into_iter().map(|n| (n, (r.below(50) as f32, r.below(50) as f32))).collect());
                }
                let new = restyler.restyle(&old, &styles, &doc, &author, &ctx);
                let mut whole = Restyler { sizes: restyler.sizes.clone(), ..Default::default() };
                if let Some(d) = difference(&doc, &new, &whole.style(&doc, &author, &ctx)) {
                    let css: Vec<&str> = sheets.iter().map(|(css, _)| css.as_str()).collect();
                    panic!("seed {seed}, step {step}: {d}\nchanges {said:?}\nstate {state:?}\n{}", css.join("\n"));
                }
                redone += restyler.changed;
                total += new.element_count();
                styles = new;
            }
            (redone, total)
        };
        let seeds = std::env::var("OXIDE_SEEDS").ok().and_then(|s| s.parse().ok()).unwrap_or(150);
        let (redone, total) = (1..=seeds).into_par_iter().map(run).reduce(|| (0, 0), |a, b| (a.0 + b.0, a.1 + b.1));
        assert!(redone * 2 < total, "most are left alone: {redone} of {total} changed");
    }
}
