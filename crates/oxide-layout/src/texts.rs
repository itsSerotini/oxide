//! The text of a laid out page as someone reads it: what is found in it, what words and
//! paragraphs are, and what is selected.
//!
//! Places in the text are told by text node and character ([`Point`]), not by where they
//! are in a display list: they still mean the same when the page is laid out again.

use std::cmp::Ordering;
use std::collections::HashMap;
use std::ops::Range;

use oxide_html::{Document, NodeId};

use crate::display::{Join, Source};
use crate::{DisplayList, PaintItem};

/// Hits told apart in one page, at most.
pub const MAX_HITS: usize = 100_000;
/// Characters that are looked for, at most.
pub const MAX_QUERY: usize = 1000;

/// A place between two characters of a text node: before its `at`th one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Point {
    pub node: NodeId,
    pub at: u32,
}

/// A run of text in a display list: what it shows, where that is from.
struct Run<'a> {
    text: &'a str,
    source: Option<&'a Source>,
    before: Join,
    block: u32,
}

fn run(item: &PaintItem) -> Option<Run<'_>> {
    match item {
        PaintItem::Text { text, source, before, block, .. } => Some(Run { text, source: source.as_ref(), before: *before, block: *block }),
        _ => None,
    }
}

/// The place `chars` characters into an item (`None`: it isn't text of the page's own).
pub fn point(list: &DisplayList, item: usize, chars: usize) -> Option<Point> {
    let Run { text, source, .. } = run(list.items.get(item)?)?;
    let source = source?;
    let len = text.chars().count();
    // The end of a run is after its last character, whatever the node goes on with.
    let at = if chars < len { source.char_of(chars) } else { source.char_of(len.max(1) - 1) + 1 };
    Some(Point { node: source.node, at: at as u32 })
}

/// The order texts (and `<iframe>`s, which have texts of their own) come in.
#[derive(Debug, Default)]
pub struct Order(HashMap<NodeId, u32>);

impl Order {
    pub fn new(doc: &Document) -> Self {
        Self(doc.flat_texts().into_iter().zip(0..).collect())
    }

    /// Where a node comes. Those that aren't there are last.
    pub fn of(&self, node: NodeId) -> u32 {
        self.0.get(&node).copied().unwrap_or(u32::MAX)
    }

    pub fn cmp(&self, a: Point, b: Point) -> Ordering {
        (self.of(a.node), a.at).cmp(&(self.of(b.node), b.at))
    }

    /// What is from one place to another, whichever comes first (`None`: nothing, or
    /// they aren't in the page).
    pub fn between(&self, a: Point, b: Point) -> Option<Span> {
        let (a, b) = ((self.of(a.node), a.at), (self.of(b.node), b.at));
        (a != b && a.0 != u32::MAX && b.0 != u32::MAX).then(|| Span { from: a.min(b), to: a.max(b) })
    }
}

/// A stretch of a page's text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Span {
    from: (u32, u32),
    to: (u32, u32),
}

impl Span {
    /// The characters of an item that are in it.
    pub fn of(&self, item: &PaintItem, order: &Order) -> Option<Range<usize>> {
        let Run { text, source: Some(source), .. } = run(item)? else { return None };
        let i = order.of(source.node);
        if i < self.from.0 || i > self.to.0 {
            return None;
        }
        let len = text.chars().count();
        let from = if i == self.from.0 { source.shown(self.from.1 as usize, len) } else { 0 };
        let to = if i == self.to.0 { source.shown(self.to.1 as usize, len) } else { len };
        (from < to).then_some(from..to)
    }

    /// Its text, in the order of the document, with line breaks between lines of their own.
    /// `may`: whether the text of a node can be.
    pub fn text(&self, list: &DisplayList, order: &Order, may: &dyn Fn(NodeId) -> bool) -> String {
        struct Part<'a> {
            text: &'a str,
            chars: Range<usize>,
            whole: usize,
            before: Join,
            block: u32,
            at: (f32, f32, f32, f32),
        }
        let mut parts: Vec<((u32, usize), Part<'_>)> = Vec::new();
        for item in &list.items {
            if let Some(chars) = self.of(item, order)
                && let PaintItem::Text { x, y, width, font, text, before, block, source: Some(source), .. } = item
                && may(source.node)
            {
                let whole = text.chars().count();
                let at = (*x, *y, x + width, font.line_height);
                parts.push(((order.of(source.node), source.char_of(0)), Part { text, chars, whole, before: *before, block: *block, at }));
            }
        }
        parts.sort_by_key(|p| p.0);
        let mut out = String::new();
        let mut last: Option<&Part<'_>> = None;
        for (_, p) in &parts {
            if let Some(l) = last {
                let same_line = (p.at.1 - l.at.1).abs() <= l.at.3 * 0.5;
                let whole = l.chars.end == l.whole && p.chars.start == 0;
                out.push_str(match p.before {
                    _ if !whole => "",
                    _ if p.block != l.block && same_line => {
                        if p.at.0 > l.at.2 + 1.0 && !out.ends_with(' ') {
                            " "
                        } else {
                            ""
                        }
                    }
                    _ if p.block != l.block => "\n",
                    Join::Nothing => "",
                    Join::Space | Join::Object => " ",
                    Join::Break => "\n",
                });
            }
            out.extend(p.text.chars().skip(p.chars.start).take(p.chars.len()));
            last = Some(p);
        }
        out
    }
}

/// Every place of the page's text, from the first to the last.
pub fn all(list: &DisplayList, order: &Order) -> Option<(Point, Point)> {
    let ends = |i: usize| Some((point(list, i, 0)?, point(list, i, usize::MAX)?));
    let mut found: Option<(Point, Point)> = None;
    for (a, b) in (0..list.items.len()).filter_map(ends).filter(|(a, _)| order.of(a.node) != u32::MAX) {
        found = Some(match found {
            None => (a, b),
            Some((x, y)) => (if order.cmp(a, x).is_lt() { a } else { x }, if order.cmp(b, y).is_gt() { b } else { y }),
        });
    }
    found
}

/// A character of a block of text and where it is: the item, and which one of it that is.
/// What is between two items is `item: u32::MAX`.
#[derive(Clone, Copy)]
struct Shown {
    c: char,
    item: u32,
    at: u32,
}

const NOWHERE: u32 = u32::MAX;

/// Reads the block of text that item `i` is in.
fn block(list: &DisplayList, i: usize) -> Vec<Shown> {
    let Some(of) = list.items.get(i).and_then(run).map(|r| r.block) else { return Vec::new() };
    let other = |i: &PaintItem| run(i).is_some_and(|r| r.block != of);
    let from = list.items[..i].iter().rposition(other).map_or(0, |p| p + 1);
    let to = list.items[i..].iter().position(other).map_or(list.items.len(), |p| i + p);
    let mut out: Vec<Shown> = Vec::new();
    let mut join = Join::Nothing;
    for (i, r) in list.items[from..to].iter().enumerate().filter_map(|(i, it)| Some((i + from, run(it)?))) {
        join = join.and(r.before);
        if r.source.is_none() {
            continue;
        }
        let between = match join {
            Join::Nothing => None,
            Join::Space => Some(' '),
            Join::Object => Some('\u{fffc}'),
            Join::Break => Some('\n'),
        };
        out.extend(between.map(|c| Shown { c, item: NOWHERE, at: 0 }));
        out.extend(r.text.chars().zip(0..).map(|(c, at)| Shown { c, item: i as u32, at }));
        join = Join::Nothing;
    }
    out
}

/// The ends of `chars` of a block.
fn ends(list: &DisplayList, block: &[Shown], chars: Range<usize>) -> Option<(Point, Point)> {
    let mut inside = block[chars].iter().filter(|s| s.item != NOWHERE);
    let first = inside.next()?;
    let last = inside.next_back().unwrap_or(first);
    Some((point(list, first.item as usize, first.at as usize)?, point(list, last.item as usize, last.at as usize + 1)?))
}

#[derive(PartialEq, Eq, Clone, Copy)]
enum Kind {
    Word,
    /// An ideograph: a word of its own.
    Single,
    Space,
    Other,
}

fn kind(c: char) -> Kind {
    match c {
        '\u{3040}'..='\u{30ff}'
        | '\u{3400}'..='\u{4dbf}'
        | '\u{4e00}'..='\u{9fff}'
        | '\u{f900}'..='\u{faff}'
        | '\u{20000}'..='\u{3ffff}' => Kind::Single,
        _ if c.is_alphanumeric() || c == '_' || is_mark(c) => Kind::Word,
        _ if c.is_whitespace() => Kind::Space,
        _ => Kind::Other,
    }
}

fn is_mark(c: char) -> bool {
    matches!(c, '\u{300}'..='\u{36f}' | '\u{ad}' | '\u{200c}' | '\u{200d}')
}

/// The word at a place in an item (or the spaces, or the sign), wherever its parts are.
pub fn word_at(list: &DisplayList, item: usize, chars: usize) -> Option<(Point, Point)> {
    let b = block(list, item);
    let first = b.iter().position(|s| s.item == item as u32)?;
    let len = b[first..].iter().take_while(|s| s.item == item as u32).count();
    let mut i = first + chars.min(len);
    // Past the end of a word, that one is meant.
    let wordy = |i: usize| b.get(i).is_some_and(|s| s.item != NOWHERE && matches!(kind(s.c), Kind::Word | Kind::Single));
    if i > first && (i == first + len || !wordy(i) && wordy(i - 1)) {
        i -= 1;
    }
    let k = kind(b.get(i)?.c);
    let quote =
        |i: usize| matches!(b[i].c, '\'' | '’') && i > 0 && [i - 1, i + 1].iter().all(|&j| b.get(j).is_some_and(|s| s.c.is_alphabetic()));
    let same = |j: usize| (kind(b[j].c) == k && b[j].item != NOWHERE) || k == Kind::Word && quote(j);
    let (mut from, mut to) = (i, i + 1);
    if matches!(k, Kind::Word | Kind::Space) {
        while from > 0 && same(from - 1) {
            from -= 1;
        }
        while to < b.len() && same(to) {
            to += 1;
        }
    }
    ends(list, &b, from..to)
}

/// The paragraph an item is in: up to the next line break of the page's own.
pub fn paragraph_at(list: &DisplayList, item: usize) -> Option<(Point, Point)> {
    let b = block(list, item);
    let i = b.iter().position(|s| s.item == item as u32)?;
    let breaks = |s: &Shown| s.c == '\n';
    let from = b[..i].iter().rposition(breaks).map_or(0, |p| p + 1);
    let to = b[i..].iter().position(breaks).map_or(b.len(), |p| i + p);
    ends(list, &b, from..to)
}

// ---- finding ---------------------------------------------------------------------------

/// The letter without its accents, for a small one of the Latin alphabet.
fn plain(c: char) -> char {
    match c {
        '\u{0}'..='\u{bf}' => c,
        'à'..='å' | 'ā' | 'ă' | 'ą' | 'ǎ' | 'ạ'..='ặ' => 'a',
        'ç' | 'ć' | 'ĉ' | 'ċ' | 'č' => 'c',
        'ď' => 'd',
        'è'..='ë' | 'ē' | 'ĕ' | 'ė' | 'ę' | 'ě' | 'ẹ'..='ệ' => 'e',
        'ĝ' | 'ğ' | 'ġ' | 'ģ' => 'g',
        'ĥ' => 'h',
        'ì'..='ï' | 'ĩ' | 'ī' | 'ĭ' | 'į' | 'ǐ' | 'ỉ'..='ị' => 'i',
        'ĵ' => 'j',
        'ķ' => 'k',
        'ĺ' | 'ļ' | 'ľ' => 'l',
        'ñ' | 'ń' | 'ņ' | 'ň' => 'n',
        'ò'..='ö' | 'ō' | 'ŏ' | 'ő' | 'ơ' | 'ǒ' | 'ọ'..='ợ' => 'o',
        'ŕ' | 'ŗ' | 'ř' => 'r',
        'ś' | 'ŝ' | 'ş' | 'š' | 'ș' => 's',
        'ţ' | 'ť' | 'ț' => 't',
        'ù'..='ü' | 'ũ' | 'ū' | 'ŭ' | 'ů' | 'ű' | 'ų' | 'ư' | 'ǔ' | 'ụ'..='ự' => 'u',
        'ŵ' => 'w',
        'ý' | 'ÿ' | 'ŷ' | 'ỳ'..='ỹ' => 'y',
        'ź' | 'ż' | 'ž' => 'z',
        _ => c,
    }
}

/// What a character counts as when looking for it (`None`: as nothing).
fn folded(c: char, case: bool) -> Option<char> {
    let c = match c {
        '\n' | '\u{fffc}' => return Some('\n'),
        '\u{ad}' | '\u{200b}'..='\u{200f}' | '\u{2060}' | '\u{feff}' => return None,
        '‘' | '’' => '\'',
        '“' | '”' => '"',
        c if c.is_whitespace() => ' ',
        c => c,
    };
    if case {
        return Some(c);
    }
    if is_mark(c) {
        return None;
    }
    // ("İ" is an "i" and a mark.)
    Some(plain(if c.is_ascii() { c.to_ascii_lowercase() } else { c.to_lowercase().next().unwrap_or(c) }))
}

/// What to look for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Query {
    chars: Vec<char>,
    case: bool,
    /// Where to go on when the character after the first `i` isn't the right one.
    back: Vec<u32>,
}

impl Query {
    /// `None`: there is nothing to look for in it. `case`: capitals and accents matter.
    pub fn new(text: &str, case: bool) -> Option<Self> {
        let mut chars: Vec<char> = Vec::new();
        // (A line break can't be found.)
        for c in text.chars().map(|c| if c.is_whitespace() { ' ' } else { c }).filter_map(|c| folded(c, case)).take(MAX_QUERY) {
            if c != ' ' || chars.last() != Some(&' ') {
                chars.push(c);
            }
        }
        if chars.is_empty() {
            return None;
        }
        let mut back = vec![0u32; chars.len()];
        let mut k = 0;
        for i in 1..chars.len() {
            while k > 0 && chars[i] != chars[k] {
                k = back[k - 1] as usize;
            }
            k += usize::from(chars[i] == chars[k]);
            back[i] = k as u32;
        }
        Some(Self { chars, case, back })
    }
}

/// The characters of a text node that belong to hit number `hit`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Part {
    pub node: NodeId,
    pub from: u32,
    pub to: u32,
    pub hit: u32,
}

/// What was found in a page.
#[derive(Debug, Clone, Default)]
pub struct Found {
    /// In the order of the document; one hit's follow each other.
    parts: Vec<Part>,
    /// Where each hit's parts start.
    hits: Vec<u32>,
    /// Those in each text node.
    by_node: HashMap<NodeId, Vec<u32>>,
    /// There are more than these.
    pub more: bool,
}

impl Found {
    pub fn len(&self) -> usize {
        self.hits.len()
    }

    pub fn is_empty(&self) -> bool {
        self.hits.is_empty()
    }

    /// The parts of a hit.
    pub fn hit(&self, n: usize) -> &[Part] {
        let Some(&from) = self.hits.get(n) else { return &[] };
        let to = self.hits.get(n + 1).map_or(self.parts.len(), |&t| t as usize);
        &self.parts[from as usize..to]
    }

    /// The hits an item shows some of, each with the characters of the item.
    pub fn within<'a>(&'a self, item: &'a PaintItem) -> impl Iterator<Item = (u32, Range<usize>)> + 'a {
        let run = run(item).and_then(|r| Some((r.source?, r.text)));
        let parts = run.and_then(|(s, _)| self.by_node.get(&s.node)).map_or(&[][..], Vec::as_slice);
        let len = run.map_or(0, |(_, text)| if parts.is_empty() { 0 } else { text.chars().count() });
        // (Hits in a node don't overlap: they and their ends are in order.)
        let start = run.map_or(0, |(s, _)| s.char_of(0) as u32);
        let first = parts.partition_point(|&p| self.parts[p as usize].to <= start);
        parts[first..].iter().map_while(move |&p| {
            let (p, (source, _)) = (self.parts[p as usize], run?);
            let range = source.shown(p.from as usize, len)..source.shown(p.to as usize, len);
            (range.start < len).then_some((p.hit, range))
        })
    }
}

/// Finds `query` in the text of `list`, in `order`. `stop` is asked now and then whether
/// nobody wants to know any more (`None` then).
pub fn find(list: &DisplayList, order: &Order, query: &Query, stop: &dyn Fn() -> bool) -> Option<Found> {
    struct Hit {
        at: (u32, u32),
        parts: Vec<(NodeId, u32, u32)>,
    }
    let q = &query.chars;
    let mut hits: Vec<Hit> = Vec::new();
    // The last characters that may be part of one: only as many as the query has.
    let mut places: Vec<Option<(u32, u32)>> = vec![None; q.len()];
    let (mut n, mut k) = (0usize, 0usize);
    let mut block = None;
    let mut join = Join::Break;
    let mut last = '\n';
    let mut more = false;
    let mut steps = 0usize;
    'all: for (i, item) in list.items.iter().enumerate() {
        steps += 1;
        if steps.is_multiple_of(4096) && stop() {
            return None;
        }
        let Some(Run { text, source, before, block: b }) = run(item) else { continue };
        if block != Some(b) {
            (block, join) = (Some(b), Join::Break);
        }
        join = join.and(before);
        if source.is_none() {
            continue;
        }
        let between = match join {
            Join::Nothing => None,
            Join::Space => Some(' '),
            Join::Object | Join::Break => Some('\n'),
        };
        join = Join::Nothing;
        let between = between.map(|c| (c, None)).into_iter();
        for (c, place) in between.chain(text.chars().zip(0..).map(|(c, at)| (c, Some((i as u32, at))))) {
            steps += 1;
            if steps.is_multiple_of(65536) && stop() {
                return None;
            }
            let Some(c) = folded(c, query.case) else { continue };
            if c == ' ' && last == ' ' {
                continue;
            }
            last = c;
            places[n % q.len()] = place;
            n += 1;
            while k > 0 && q[k] != c {
                k = query.back[k - 1] as usize;
            }
            k += usize::from(q[k] == c);
            if k < q.len() {
                continue;
            }
            k = 0;
            if hits.len() == MAX_HITS {
                more = true;
                break 'all;
            }
            // The parts, from the places in the order they were read in.
            let mut parts: Vec<(NodeId, u32, u32)> = Vec::new();
            for (item, at) in (0..q.len()).filter_map(|j| places[(n + j) % q.len()]) {
                let Some(source) = run(&list.items[item as usize]).and_then(|r| r.source) else { continue };
                let at = source.char_of(at as usize) as u32;
                match parts.last_mut() {
                    Some(p) if p.0 == source.node && at >= p.1 => p.2 = at + 1,
                    _ => parts.push((source.node, at, at + 1)),
                }
            }
            if let Some(&(node, at, _)) = parts.first() {
                hits.push(Hit { at: (order.of(node), at), parts });
            }
        }
    }
    hits.sort_by_key(|h| h.at);
    let mut found = Found { more, ..Found::default() };
    for (hit, h) in hits.into_iter().enumerate() {
        found.hits.push(found.parts.len() as u32);
        for (node, from, to) in h.parts {
            found.by_node.entry(node).or_default().push(found.parts.len() as u32);
            found.parts.push(Part { node, from, to, hit: hit as u32 });
        }
    }
    for parts in found.by_node.values_mut() {
        parts.sort_by_key(|&p| found.parts[p as usize].from);
    }
    Some(found)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{FixedMeasurer, layout_document};
    use oxide_css::{StyleContext, compute_styles, parse_stylesheet};

    fn laid_out(html: &str, width: f32) -> (Document, DisplayList) {
        let (css, html) = html.split_once("</style>").unwrap_or(("", html));
        let doc = oxide_html::parse(html);
        let styles = compute_styles(&doc, &[&parse_stylesheet(css)], &StyleContext::default());
        let list = layout_document(&doc, &styles, width, 600.0, &mut FixedMeasurer, &|_| None).0;
        (doc, list)
    }

    fn found(html: &str, width: f32, query: &str) -> Vec<String> {
        let (doc, list) = laid_out(html, width);
        let found = find(&list, &Order::new(&doc), &Query::new(query, false).unwrap(), &|| false).unwrap();
        let text = |p: &Part| -> String {
            let t: Vec<char> = doc.node(p.node).text().unwrap().chars().collect();
            t[p.from as usize..p.to as usize].iter().collect()
        };
        (0..found.len()).map(|i| found.hit(i).iter().map(text).collect::<Vec<_>>().join("|")).collect()
    }

    fn selected(list: &DisplayList, doc: &Document, (a, b): (Point, Point)) -> String {
        let order = Order::new(doc);
        order.between(a, b).map_or(String::new(), |s| s.text(list, &order, &|_| true))
    }

    fn item(list: &DisplayList, with: &str) -> usize {
        list.items.iter().position(|i| matches!(i, PaintItem::Text { text, .. } if text.contains(with))).unwrap()
    }

    #[test]
    fn finds_across_elements_and_lines_but_not_blocks() {
        assert_eq!(found("<p>one <b>tw</b>o three", 1000.0, "two"), ["tw|o"]);
        assert_eq!(found("<p>one <b>two</b> three", 1000.0, "e two t"), ["e|two| t"]);
        // Wrapped after "one": the line break is a space.
        assert_eq!(found("<p>one\n\t two three", 40.0, "ONE  two"), ["one\n\t two"]);
        assert!(found("<p>one</p><p>two", 1000.0, "one two").is_empty());
        assert!(found("<p>one<br>two", 1000.0, "one two").is_empty());
        assert!(found("<p>one<br>two", 1000.0, "onetwo").is_empty());
        assert_eq!(found("<pre>a   b\nb</pre>", 1000.0, "a b"), ["a   b"]);
    }

    #[test]
    fn capitals_accents_and_quotes_are_all_the_same() {
        assert_eq!(found("<p>Ação AÇÃO acao", 1000.0, "acao"), ["Ação", "AÇÃO", "acao"]);
        assert_eq!(found("<p>Ac\u{327}a\u{303}o it’s", 1000.0, "ação").len(), 1);
        assert_eq!(found("<p>it’s", 1000.0, "it's"), ["it’s"]);
        assert_eq!(found("<p style='text-transform:uppercase'>straße weiß", 1000.0, "weiss"), ["weiß"]);
        assert_eq!(found("<pre style='text-transform:uppercase'>straße  weiße", 1000.0, "e"), ["e", "e", "e"]);
        let (doc, list) = laid_out("<p>Ab ab", 1000.0);
        assert_eq!(find(&list, &Order::new(&doc), &Query::new("ab", true).unwrap(), &|| false).unwrap().len(), 1);
    }

    #[test]
    fn hits_do_not_overlap_and_have_a_limit() {
        assert_eq!(found("<p>aaaaa", 1000.0, "aa").len(), 2);
        assert_eq!(found("<p>abababac", 1000.0, "ababac").len(), 1);
        let (doc, list) = laid_out(&format!("<p>{}", "a".repeat(MAX_HITS + 5)), 1e9);
        let f = find(&list, &Order::new(&doc), &Query::new("a", false).unwrap(), &|| false).unwrap();
        assert_eq!((f.len(), f.more), (MAX_HITS, true));
        assert!(find(&list, &Order::new(&doc), &Query::new("a", false).unwrap(), &|| true).is_none(), "it can be stopped");
        assert!(Query::new("", false).is_none());
    }

    #[test]
    fn hits_are_in_the_order_of_the_document_and_show_where_they_are() {
        let (doc, list) = laid_out("<div style='position:absolute'>x1</div><p>x2 <b>x</b>3 x</p>", 1000.0);
        let order = Order::new(&doc);
        let f = find(&list, &order, &Query::new("x", false).unwrap(), &|| false).unwrap();
        assert_eq!(f.len(), 4);
        let shown = |with: &str| f.within(&list.items[item(&list, with)]).collect::<Vec<_>>();
        assert_eq!(shown("x1"), [(0, 0..1)]);
        assert_eq!(shown("x2"), [(1, 0..1)]);
        assert_eq!(shown("3 x"), [(3, 2..3)]);
    }

    #[test]
    fn what_is_generated_or_hidden_is_not_found() {
        let css = "b::before { content: 'dot' } i { visibility: hidden }</style>";
        assert!(found(&format!("{css}<p><b></b><i>dot</i><s style='display:none'>dot</s>"), 1000.0, "dot").is_empty());
        assert_eq!(found(&format!("{css}<p>on<b>e</b>"), 1000.0, "one").len(), 1, "it isn't between the letters either");
    }

    #[test]
    fn words_and_paragraphs() {
        let (doc, list) = laid_out("<p>Say <b>hel</b>lo, don't  go<br>next line</p><p>other", 1000.0);
        let word = |with: &str, at| selected(&list, &doc, word_at(&list, item(&list, with), at).unwrap());
        assert_eq!(word("hel", 1), "hello");
        assert_eq!(word("lo, don't", 1), "hello");
        assert_eq!(word("lo, don't", 6), "don't");
        assert_eq!(word("Say", 0), "Say");
        assert_eq!(word("Say", 3), "Say", "just after a word");
        assert_eq!(selected(&list, &doc, paragraph_at(&list, item(&list, "hel")).unwrap()), "Say hello, don't go");
        assert_eq!(selected(&list, &doc, paragraph_at(&list, item(&list, "next")).unwrap()), "next line");
    }

    #[test]
    fn selected_text_reads_as_the_page_does() {
        let (doc, list) = laid_out("<p>one <b>two</b> three</p><p>four", 40.0);
        let order = Order::new(&doc);
        let everything = all(&list, &order).unwrap();
        assert_eq!(selected(&list, &doc, everything), "one two three\nfour");
        assert_eq!(selected(&list, &doc, (everything.1, everything.0)), "one two three\nfour", "backwards too");
        assert_eq!(selected(&list, &doc, (everything.0, everything.0)), "");
    }

    #[test]
    fn places_are_those_of_the_text_node() {
        let (_, list) = laid_out("<p>\n  one   two\tthree</p>", 1000.0);
        let at = |c| point(&list, item(&list, "one two three"), c).unwrap().at;
        assert_eq!([at(0), at(3), at(4), at(7), at(8), at(13)], [3, 6, 9, 12, 13, 18]);
        let (_, list) = laid_out("<pre>a\tb\nc", 1000.0);
        let i = item(&list, "b");
        assert_eq!([0, 1, 8, 9, 10].map(|c| point(&list, i, c).unwrap().at), [0, 1, 1, 2, 3]);
        assert_eq!(point(&list, item(&list, "c"), 0).unwrap().at, 4);
        // A word too long for its line is in parts.
        let (_, list) = laid_out("<p style='overflow-wrap:anywhere'>abcdefghij", 40.0);
        let starts: Vec<u32> = (0..list.items.len()).filter_map(|i| point(&list, i, 0)).map(|p| p.at).collect();
        assert_eq!(starts, [0, 3, 6, 9]);
    }
}
