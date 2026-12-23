//! What the ad blocker hides in a document: elements its lists name, as a style sheet of
//! the browser's own that no page's can overrule ([`Stylesheet::over_all`]).
//!
//! It exists only here, in the browser process: scripts find neither the sheet nor its rules.
//! From the lists come selectors and nothing else, and each is a rule of its own.

use std::collections::HashSet;
use std::sync::Arc;

use oxide_css::parser::Rule;
use oxide_css::{Stylesheet, parse_stylesheet};
use oxide_html::{Atom, Document};
use oxide_net::filter::{Filters, Hide};
use parking_lot::Mutex;
use url::Url;

/// The most rules for one document: sites get a few thousand.
const MAX_RULES: usize = 20_000;
/// The most classes and ids of one document that are looked up, and the longest: what a
/// page's scripts make up must not fill the browser's memory.
const MAX_NAMES: usize = 50_000;
const MAX_NAME: usize = 200;

pub struct Hiding {
    filters: Filters,
    hide: Hide,
    seen: Mutex<Seen>,
}

/// What the document had so far, and the sheet for that.
#[derive(Default)]
struct Seen {
    classes: HashSet<Atom>,
    ids: HashSet<Atom>,
    rules: usize,
    sheet: Arc<Stylesheet>,
}

impl std::fmt::Debug for Hiding {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Hiding({} selectors)", self.seen.lock().rules)
    }
}

impl Hiding {
    /// For a document. `None` if nothing is hidden in it. `top`: the page the user is on.
    pub async fn of(filters: Option<&Filters>, document: &Url, top: &Url) -> Option<Arc<Self>> {
        let filters = filters?.clone();
        let mut hide = filters.hide(document, top).await?;
        let selectors = std::mem::take(&mut hide.selectors);
        let read = move || {
            let mut selectors = selectors;
            // Sets have no order; the page should always look the same.
            selectors.sort_unstable();
            Seen { rules: selectors.len(), sheet: Arc::new(sheet_of(&selectors)), ..Default::default() }
        };
        let seen = tokio::task::spawn_blocking(read).await.ok()?;
        Some(Arc::new(Self { filters, hide, seen: Mutex::new(seen) }))
    }

    /// The sheet for the document it was last asked for.
    pub fn current(&self) -> Arc<Stylesheet> {
        self.seen.lock().sheet.clone()
    }

    /// The sheet for a document as it is now: lists name so many classes and ids that only
    /// those which occur are looked up.
    pub fn sheet(&self, doc: &Document) -> Arc<Stylesheet> {
        let mut seen = self.seen.lock();
        if self.hide.only_named || seen.rules >= MAX_RULES {
            return seen.sheet.clone();
        }
        let (mut classes, mut ids) = (Vec::new(), Vec::new());
        for n in doc.descendants(Document::ROOT) {
            let Some(e) = doc.element(n) else { continue };
            for c in &e.classes {
                if c.len() <= MAX_NAME && seen.classes.len() < MAX_NAMES && !seen.classes.contains(c) {
                    seen.classes.insert(c.clone());
                    classes.push(c.clone());
                }
            }
            if let Some(i) = &e.id
                && i.len() <= MAX_NAME
                && seen.ids.len() < MAX_NAMES
                && !seen.ids.contains(i)
            {
                seen.ids.insert(i.clone());
                ids.push(i.clone());
            }
        }
        if !classes.is_empty() || !ids.is_empty() {
            let more = self.filters.hide_more(&self.hide, classes.iter().map(|a| &**a), ids.iter().map(|a| &**a));
            if !more.is_empty() {
                let mut rules = (*seen.sheet.rules).clone();
                rules.extend(sheet_of(&more).rules.iter().cloned());
                seen.rules += more.len();
                seen.sheet = Arc::new(Stylesheet { rules: Arc::new(rules), over_all: true, ..Default::default() });
            }
        }
        seen.sheet.clone()
    }
}

/// A rule for each selector that is one. Each is read by itself: what one leaves open
/// would swallow those after it.
fn sheet_of(selectors: &[String]) -> Stylesheet {
    // What could end a rule or begin something else is in no selector that means elements.
    let sound = |s: &&String| {
        s.len() < 4096 && !s.trim_start().starts_with('@') && !s.ends_with('\\') && !s.contains(['{', '}']) && !s.contains("/*")
    };
    let mut rules = Vec::with_capacity(selectors.len());
    let mut css = String::new();
    for s in selectors.iter().filter(sound).take(MAX_RULES) {
        css.clear();
        css += s;
        css += "{display:none!important}";
        rules.extend(parse_stylesheet(&css).rules.iter().filter(|r| matches!(r, Rule::Style(_))).cloned());
    }
    Stylesheet { rules: Arc::new(rules), over_all: true, ..Default::default() }
}

#[cfg(test)]
mod tests {
    use super::*;
    use oxide_css::{StyleContext, compute_styles};

    fn shown(rules: &str, html: &str, id: &str) -> bool {
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let url = Url::parse("https://news.example/").unwrap();
        let hiding = rt.block_on(Hiding::of(Some(&Filters::of_rules(rules)), &url, &url)).unwrap();
        let doc = oxide_html::parse(html);
        let page = parse_stylesheet("#a { display: block !important } .late { display: block }");
        let hide = hiding.sheet(&doc);
        let styles = compute_styles(&doc, &[&page, &hide], &StyleContext::default());
        let n = doc.descendants(Document::ROOT).find(|&n| doc.element(n).is_some_and(|e| e.id.as_deref() == Some(id))).unwrap();
        styles.get(n).is_some_and(|s| s.display != oxide_css::style::Display::None)
    }

    #[test]
    fn pages_cant_show_what_is_hidden() {
        let html = "<div id=a class='ad-box' style='display:block!important'>x</div><p id=b data-ad=1>y</p><p id=c>z</p>";
        let rules = "##.ad-box\nnews.example##[data-ad]\nother.example###c\n";
        assert!(!shown(rules, html, "a") && !shown(rules, html, "b") && shown(rules, html, "c"));
    }

    #[test]
    fn lists_only_hide() {
        for bad in ["##b}*{display:none", "##@import url(//x.example)", "##:not(", "##p:has(", "##/*", "##\"", "##p::before", "##p\\"] {
            assert!(shown(bad, "<p id=c>x</p>", "c"), "{bad}");
        }
        assert!(!shown("##b[\n##\"\nnews.example##p#c\n", "<p id=c>x</p>", "c"), "a bad rule spoils no other");
    }

    #[test]
    fn what_comes_later_is_hidden_too() {
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let url = Url::parse("https://news.example/").unwrap();
        let h = rt.block_on(Hiding::of(Some(&Filters::of_rules("##.one\n##.two\n")), &url, &url)).unwrap();
        let (first, second) = (oxide_html::parse("<p class=one>"), oxide_html::parse("<p class=two>"));
        let a = h.sheet(&first);
        assert_eq!(a.rules.len(), 1);
        assert!(Arc::ptr_eq(&a, &h.sheet(&first)), "nothing new, the same sheet");
        assert_eq!(h.sheet(&second).rules.len(), 2);
        assert_eq!(h.current().rules.len(), 2);
        // Names without end are not all kept.
        let many: String = (0..MAX_NAMES + 10).map(|i| format!("c{i} ")).collect();
        let many = format!("<p class='{many}'>");
        h.sheet(&oxide_html::parse(&many));
        assert_eq!(h.seen.lock().classes.len(), MAX_NAMES);
    }
}
