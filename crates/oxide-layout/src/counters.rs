//! What the counters of a page are where (CSS Lists 3 §4): the text of generated content
//! that writes them, and the numbers of list items that count in ways of their own.

use std::collections::HashMap;
use std::sync::Arc;

use oxide_css::counters::{CounterStyles, Part};
use oxide_css::style::Display;
use oxide_css::{ComputedStyle, Styles};
use oxide_html::{Document, NodeId};

/// Characters all of it may take, as `counters()` can write every counter around.
const MAX_TEXT: usize = 1_000_000;

/// The counter list items count with.
const ITEMS: &str = "list-item";

#[derive(Debug, Default)]
pub(crate) struct Counted {
    /// Of `::before` (`false`) and `::after`.
    texts: HashMap<(NodeId, bool), String>,
    items: HashMap<NodeId, i64>,
}

impl Counted {
    /// The text of an element's `::before` or `::after`.
    pub fn text(&self, n: NodeId, after: bool, style: &ComputedStyle) -> String {
        if let Some(t) = self.texts.get(&(n, after)) {
            return t.clone();
        }
        let part = |p: &Part| if let Part::Text(t) = p { t.to_string() } else { String::new() };
        style.content.iter().flat_map(|c| c.iter()).map(part).collect()
    }

    /// The number of a list item, if not just its place in the list.
    pub fn item(&self, n: NodeId) -> Option<i64> {
        self.items.get(&n).copied()
    }
}

/// A counter: where it was made is a level of the tree. It is there for what comes after it
/// in the same element.
struct Counter {
    name: Arc<str>,
    level: u32,
    value: i64,
    /// The page says what it is.
    own: bool,
}

struct Count<'a> {
    doc: &'a Document,
    styles: &'a Styles,
    written: &'a CounterStyles,
    counters: Vec<Counter>,
    room: usize,
    out: Counted,
}

/// Whether generated content writes a counter.
pub(crate) fn writes(s: &ComputedStyle) -> bool {
    s.content.iter().flat_map(|c| c.iter()).any(|p| matches!(p, Part::Counter { .. }))
}

/// Whether an element says something of the counter of list items.
pub(crate) fn changes_items(s: &ComputedStyle) -> bool {
    [&s.counter_reset, &s.counter_increment, &s.counter_set].into_iter().flatten().any(|c| c.iter().any(|(n, _)| &**n == ITEMS))
}

/// Goes through the page. `ordinal`: a list item's place.
pub(crate) fn count(doc: &Document, styles: &Styles, written: &CounterStyles, ordinal: fn(&Document, NodeId) -> i64) -> Counted {
    let mut c = Count { doc, styles, written, counters: Vec::new(), room: MAX_TEXT, out: Counted::default() };
    if let Some(root) = doc.document_element() {
        c.element(root, 0, ordinal);
    }
    c.out
}

impl Count<'_> {
    fn element(&mut self, n: NodeId, level: u32, ordinal: fn(&Document, NodeId) -> i64) {
        let Some(style) = self.styles.get(n).filter(|s| s.display != Display::None) else { return };
        let Some(e) = self.doc.element(n) else { return };
        let own = changes_items(style);
        if matches!(&*e.name, "ol" | "ul" | "menu") && !own {
            self.reset(ITEMS.into(), level, 0);
        }
        if style.display == Display::ListItem {
            let mentioned = style.counter_increment.iter().chain(&style.counter_set).flat_map(|c| c.iter()).any(|(n, _)| &**n == ITEMS);
            let place = ordinal(self.doc, n);
            let c = self.find(ITEMS.into(), level);
            if !c.own && !own {
                c.value = place;
            } else if !mentioned {
                c.value += 1;
            }
        }
        self.change(style, level);
        if own {
            self.find(ITEMS.into(), level).own = true;
        }
        if style.display == Display::ListItem {
            let value = self.find(ITEMS.into(), level).value;
            self.out.items.insert(n, value);
        }
        self.pseudo(n, self.styles.before(n), false, level + 1);
        for c in self.doc.flat_children(n) {
            self.element(c, level + 1, ordinal);
        }
        self.pseudo(n, self.styles.after(n), true, level + 1);
        // What was made in it is not there for what comes after it.
        while self.counters.last().is_some_and(|c| c.level > level) {
            self.counters.pop();
        }
    }

    fn pseudo(&mut self, n: NodeId, style: Option<&Arc<ComputedStyle>>, after: bool, level: u32) {
        let Some(style) = style else { return };
        self.change(style, level);
        let parts = style.content.as_deref().unwrap_or_default();
        if !parts.iter().any(|p| matches!(p, Part::Counter { .. })) {
            return;
        }
        let mut text = String::new();
        for p in parts {
            match p {
                Part::Text(t) => text += t,
                Part::Image(_) => {}
                Part::Counter { name, join: None, style } => {
                    let value = self.counters.iter().rev().find(|c| c.name == *name).map_or(0, |c| c.value);
                    text += &self.written.text(value, style);
                }
                Part::Counter { name, join: Some(join), style } => {
                    let mut any = false;
                    for c in self.counters.iter().filter(|c| c.name == *name) {
                        if text.len() > self.room {
                            break;
                        }
                        if std::mem::replace(&mut any, true) {
                            text += join;
                        }
                        text += &self.written.text(c.value, style);
                    }
                    if !any {
                        text += &self.written.text(0, style);
                    }
                }
            }
        }
        if text.len() <= self.room {
            self.room -= text.len();
            self.out.texts.insert((n, after), text);
        }
    }

    fn change(&mut self, s: &ComputedStyle, level: u32) {
        for (name, value) in s.counter_reset.iter().flat_map(|c| c.iter()) {
            self.reset(name.clone(), level, i64::from(*value));
        }
        for (name, by) in s.counter_increment.iter().flat_map(|c| c.iter()) {
            self.find(name.clone(), level).value += i64::from(*by);
        }
        for (name, to) in s.counter_set.iter().flat_map(|c| c.iter()) {
            self.find(name.clone(), level).value = i64::from(*to);
        }
    }

    /// Makes a counter, instead of the one a sibling before made.
    fn reset(&mut self, name: Arc<str>, level: u32, value: i64) {
        match self.counters.iter_mut().rev().find(|c| c.name == name) {
            Some(c) if c.level == level => (c.value, c.own) = (value, false),
            _ => self.counters.push(Counter { name, level, value, own: false }),
        }
    }

    /// The innermost counter with a name; it is made if there is none.
    fn find(&mut self, name: Arc<str>, level: u32) -> &mut Counter {
        let at = self.counters.iter().rposition(|c| c.name == name).unwrap_or_else(|| {
            self.counters.push(Counter { name, level, value: 0, own: false });
            self.counters.len() - 1
        });
        &mut self.counters[at]
    }
}

#[cfg(test)]
mod tests {
    use oxide_css::{StyleContext, compute_styles, parse_stylesheet};
    use oxide_html::FormState;

    use crate::boxes::{BoxKind, InlineItem, LayoutBox, build};

    /// The generated text and the markers of a page, in order.
    fn written(html: &str, css: &str) -> Vec<String> {
        fn walk(b: &LayoutBox, out: &mut Vec<String>) {
            out.extend(b.attrs.marker.iter().map(|m| m.to_string()));
            if let BoxKind::Inline(items) = &b.kind {
                for i in items {
                    match i {
                        InlineItem::Text { text, node: None, .. } => out.push(text.clone()),
                        InlineItem::Atomic { lbox, .. } => walk(lbox, out),
                        _ => {}
                    }
                }
            }
            b.children.iter().for_each(|c| walk(c, out));
        }
        let doc = oxide_html::parse(html);
        let styles = compute_styles(&doc, &[&parse_stylesheet(css)], &StyleContext::default());
        let mut out = Vec::new();
        walk(&build(&doc, &styles, &FormState::default(), &|_| None, &mut Default::default()).unwrap(), &mut out);
        out
    }

    #[test]
    fn counters_number_chapters() {
        let html = "<h1>a</h1><h2>b</h2><h2>c</h2><h1>d</h1><h2>e</h2><p>f</p>";
        let css = "body { counter-reset: ch } h1 { counter-reset: s } h1::before { counter-increment: ch; content: counter(ch, upper-roman) '. ' }
                   h2::before { counter-increment: s 2; content: counter(ch) '.' counter(s) } p::after { content: counter(nobody) counters(ch, '-') }";
        assert_eq!(written(html, css), ["I. ", "1.2", "1.4", "II. ", "2.2", "02"]);
        // What isn't shown doesn't count.
        let css = "i { counter-increment: n } b::before { content: counter(n) } .no { display: none }";
        assert_eq!(written("<i></i><i class=no></i><i></i><b></b>", css), ["2"]);
    }

    #[test]
    fn lists_in_lists_count_for_themselves() {
        let html = "<ol><li>a<ol><li>b</li><li>c</li></ol></li><li value=7>d</li><li>e</li></ol>";
        let css = "ol { list-style: none } li::before { content: counters(list-item, '.') }";
        assert_eq!(written(html, css), ["1", "1.1", "1.2", "7", "8"]);
        assert_eq!(written(html, ""), ["1.", "1.", "2.", "7.", "8."]);
        assert_eq!(written("<ol reversed><li>a<li>b<li value=9>c<li>d</ol>", ""), ["4.", "3.", "9.", "8."]);
        let css = "ol { counter-reset: list-item 4 } li { counter-increment: list-item -1; list-style-type: lower-alpha }";
        assert_eq!(written("<ol><li>a<li>b<li>c</ol>", css), ["c.", "b.", "a."]);
        assert_eq!(written("<ol><li>a<li style='counter-set: list-item 9'>b<li>c</ol>", ""), ["1.", "9.", "10."]);
    }

    #[test]
    fn list_items_have_the_marks_a_page_makes_up() {
        let css =
            "@counter-style steps { system: cyclic; symbols: '>' '>>'; suffix: ':' } ol { list-style: steps } ul { list-style-type: '- ' }";
        assert_eq!(written("<ol><li>a<li>b<li>c</ol>", css), [">:", ">>:", ">:"]);
    }

    #[test]
    fn a_page_can_not_write_without_end() {
        let html = format!("{}<p>x</p>", "<div>".repeat(400));
        let css = "div { counter-reset: a } p::before { content: counters(a, 'xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx') }";
        assert!(written(&html, css)[0].len() < 400 * 40);
    }
}
