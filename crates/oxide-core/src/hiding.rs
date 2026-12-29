//! What the ad blocker hides in a document: elements its lists name, as a style sheet of
//! the browser's own that no page's can overrule ([`Stylesheet::over_all`]).
//!
//! It exists only here, in the browser process: scripts find neither the sheet nor its rules.
//! From the lists come selectors, and for some what is declared for them; each is a rule of
//! its own, and none gets anything from the network or writes text into the page.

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
        let mut selectors = std::mem::take(&mut hide.selectors);
        let mut styles = std::mem::take(&mut hide.styles);
        let read = move || {
            // Sets have no order; the page should always look the same.
            selectors.sort_unstable();
            styles.sort_unstable();
            let all = selectors.iter().map(|s| (&**s, HIDDEN)).chain(styles.iter().map(|(s, d)| (&**s, &**d)));
            Seen { rules: selectors.len() + styles.len(), sheet: Arc::new(sheet_of(all)), ..Default::default() }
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
        let trees = std::iter::once(Document::ROOT).chain(doc.shadow_hosts().filter_map(|h| doc.shadow_root(h)));
        for n in trees.flat_map(|t| doc.descendants(t)) {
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
                rules.extend(sheet_of(more.iter().map(|s| (&**s, HIDDEN))).rules.iter().cloned());
                seen.rules += more.len();
                seen.sheet = Arc::new(Stylesheet { rules: Arc::new(rules), over_all: true, ..Default::default() });
            }
        }
        seen.sheet.clone()
    }
}

const HIDDEN: &str = "display:none!important";

/// Whether declarations of a list do no more than style what is there.
fn is_plain(style: &str) -> bool {
    let s = style.to_ascii_lowercase();
    s.len() < 4096 && !["url", "image", "src(", "content", "{", "}", "\\", "/*", "@", "<"].iter().any(|b| s.contains(b))
}

/// A rule for each selector that is one, with what is declared for it. Each is read by
/// itself: what one leaves open would swallow those after it.
fn sheet_of<'a>(all: impl Iterator<Item = (&'a str, &'a str)>) -> Stylesheet {
    // What could end a rule or begin something else is in no selector that means elements.
    let sound = |(s, d): &(&str, &str)| {
        is_plain(d)
            && s.len() < 4096
            && !s.trim_start().starts_with('@')
            && !s.ends_with('\\')
            && !s.contains(['{', '}'])
            && !s.contains("/*")
    };
    let mut rules = Vec::new();
    let mut css = String::new();
    for (s, declared) in all.filter(sound).take(MAX_RULES) {
        css.clear();
        css += s;
        css += "{";
        css += declared;
        css += "}";
        rules.extend(parse_stylesheet(&css).rules.iter().filter(|r| matches!(r, Rule::Style(r) if r.within.is_none())).cloned());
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

    fn styled(rules: &str, doc: &Document, id: &str) -> oxide_css::ComputedStyle {
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let url = Url::parse("https://news.example/").unwrap();
        let hide = rt.block_on(Hiding::of(Some(&Filters::of_rules(rules)), &url, &url)).unwrap().sheet(doc);
        let styles = compute_styles(doc, &[&parse_stylesheet("p { margin-top: 9px !important }"), &hide], &StyleContext::default());
        let has = |&n: &oxide_html::NodeId| doc.element(n).is_some_and(|e| e.id.as_deref() == Some(id));
        styles.get((0..doc.len() as u32).map(oxide_html::NodeId).find(has).unwrap()).unwrap().clone()
    }

    #[test]
    fn lists_can_style() {
        let doc = oxide_html::parse("<p id=a class=b>x</p>");
        let seven = oxide_css::values::LengthPercentageAuto::Lp(oxide_css::values::LengthPercentage::px(7.0));
        let s = styled("news.example##.b:style(margin-top: 7px !important; opacity: 0.5 !important)\n", &doc, "a");
        assert_eq!((s.margin.top, s.opacity), (seven, 0.5));
        for bad in ["opacity: 0.5 !important; background: url(//x.example)", "opacity: 0.5 !important} p {margin-top: 7px !important"] {
            let s = styled(&format!("news.example##.b:style({bad})\n"), &doc, "a");
            assert!(s.opacity == 1.0 && s.margin.top != seven, "{bad}");
        }
        assert_eq!(styled("other.example##.b:style(opacity: 0.5 !important)\n##.x\n", &doc, "a").opacity, 1.0);
    }

    /// Also in the trees that components make, with names that occur only there.
    #[test]
    fn nothing_is_safe_in_a_shadow_tree() {
        let mut doc = oxide_html::parse("<x-ad id=host></x-ad>");
        let root = doc.attach_shadow(doc.descendants(Document::ROOT).find(|&n| doc.element(n).is_some_and(|e| e.id.is_some())).unwrap());
        doc.set_inner_html(root, "<style>.ad { display: block !important }</style><i id=in class=ad>x</i><i id=other>y</i>");
        let none = oxide_css::style::Display::None;
        assert_eq!(styled("##.ad\n", &doc, "in").display, none);
        assert_ne!(styled("##.ad\n", &doc, "other").display, none);
        assert_ne!(styled("##.xad\n", &doc, "in").display, none);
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
