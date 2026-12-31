//! Native primitives for stylesheets: `<link>` loading, the CSSOM's changes to sheets,
//! and computed styles.
//!
//! The browser process loads stylesheets and styles the page. A script that asks for a
//! computed style needs an answer at once, about the document as it is now, so the
//! renderer resolves single elements itself, with the same cascade.

use std::collections::HashMap;
use std::sync::Arc;

use oxide_css::animate::{Part, Target};
use oxide_css::container::Sizes;
use oxide_css::media::{MediaContext, MediaList};
use oxide_css::parser::{Rule, parse_values, to_css};
use oxide_css::serialize::{PROPERTIES, Used, property};
use oxide_css::sheets::{SheetPart, SheetStore, base_url};
use oxide_css::style::resolve::{Resolved, Resolver};
use oxide_css::{ComputedStyle, ElementState, Restyler, StyleContext};
use oxide_html::{Document, NodeData, NodeId};
use url::Url;

use crate::engine::{Call, Native, Result, Value};
use crate::natives::{HostRequest, State, ids, on_node, with};

/// The stylesheets the browser loaded for this page, provided by the host.
pub trait SheetSource: Send + Sync {
    /// The files of the sheet at `url`, if it has loaded.
    fn parts(&self, url: &str) -> Option<Arc<Vec<SheetPart>>>;
}

/// What a connected `<link>` loads, or a `<style>` imports.
struct LinkLoad {
    url: String,
    /// What it imports besides that.
    more: Vec<String>,
    /// `rel=stylesheet`, rather than a preload of one.
    sheet: bool,
    /// Whether its `load` or `error` event fired.
    settled: bool,
}

#[derive(Default)]
pub(crate) struct Styles {
    source: Option<Arc<dyn SheetSource>>,
    /// Sheets this side has needed the rules of.
    store: SheetStore,
    links: HashMap<NodeId, LinkLoad>,
    /// The rules, indexed, with the generation and media they are for.
    resolver: Option<(u64, MediaContext, Resolver)>,
    /// The attributes those rules select on.
    selected_attributes: std::collections::HashSet<oxide_html::Atom>,
    /// Whether any rule goes by the size of what is around.
    asks_containers: bool,
    /// How large containers are, as far as a layout has told.
    sizes: Arc<Sizes>,
    /// Styles worked out since the document or its state last changed.
    done: Resolved,
    done_for: Option<(u64, ElementState)>,
    /// The last styles of the whole document, and the document as it was.
    all: Option<(Arc<Document>, Arc<oxide_css::Styles>)>,
    restyler: Restyler,
    /// The first `<base href>`, with the generation it was looked up in.
    base: Option<(u64, Option<String>)>,
}

impl Styles {
    /// The style of one element, worked out if it isn't yet.
    fn style(&mut self, doc: &Document, state: ElementState, id: NodeId) -> Option<Arc<ComputedStyle>> {
        self.resolver.as_ref()?.2.style(doc, state, &mut self.done, id)
    }
}

/// Elements that say which stylesheets a document has.
fn is_sheet_element(doc: &Document, n: NodeId) -> bool {
    doc.element(n).is_some_and(|e| matches!(&*e.name, "style" | "link" | "base"))
}

impl State {
    /// The document as it was last styled as a whole.
    pub fn styled_document(&self) -> Option<Arc<Document>> {
        self.styles.all.as_ref().map(|a| a.0.clone())
    }

    /// Which sizes of containers the styles go by.
    pub fn sizes_known(&self) -> usize {
        Arc::as_ptr(&self.styles.sizes) as usize
    }

    /// The document changed.
    pub fn touch(&mut self) {
        self.dirty = true;
        self.generation += 1;
    }

    /// Like [`Self::touch`], when only an attribute changed.
    pub fn touch_attribute(&mut self) {
        self.touch();
        self.attribute_changes += 1;
    }

    /// `n` changed (its attributes, text or children): if that can change the document's
    /// stylesheets, they are looked up again.
    pub fn sheet_node_changed(&mut self, n: NodeId) {
        let owner = match &self.doc.node(n).data {
            NodeData::Element(_) => Some(n),
            _ => self.doc.node(n).parent,
        };
        if owner.is_some_and(|o| is_sheet_element(&self.doc, o)) {
            self.script_changed_sheets();
        }
    }

    pub fn media(&self) -> MediaContext {
        MediaContext { width: self.viewport.0, height: self.viewport.1, ..self.prefers }
    }

    /// The URL relative URLs in the page resolve against.
    pub fn base(&mut self) -> Url {
        let generation = self.sheet_generation;
        if self.styles.base.as_ref().is_none_or(|(g, _)| *g != generation) {
            let href = self.doc.find_element("base").and_then(|b| self.doc.element(b)?.attr("href").map(str::to_string));
            self.styles.base = Some((generation, href));
        }
        let href = self.styles.base.as_ref().and_then(|(_, h)| h.as_deref());
        // `about:` pages have their creator's.
        let own = if self.url.scheme() == "about" { &self.loaded_from } else { &self.url };
        href.and_then(|h| own.join(h).ok()).unwrap_or_else(|| own.clone())
    }

    /// Loads what a connected `<link>` names, if that changed.
    pub fn check_link(&mut self, n: NodeId) {
        let Some(e) = self.doc.element(n).filter(|e| &*e.name == "link") else { return };
        let rel = e.attr("rel").unwrap_or("").to_ascii_lowercase();
        let has = |k: &str| rel.split_ascii_whitespace().any(|r| r == k);
        let sheet = has("stylesheet");
        let wanted = sheet || (has("preload") && e.attr("as").is_some_and(|a| a.trim().eq_ignore_ascii_case("style")));
        let href = e.attr("href").map(str::trim).filter(|h| !h.is_empty() && wanted && e.attr("disabled").is_none());
        let url = href.and_then(|h| base_url(&self.doc, &self.loaded_from).join(h).ok()).filter(|_| self.doc.is_connected(n));
        let Some(url) = url.map(String::from) else {
            self.styles.links.remove(&n);
            return;
        };
        if self.styles.links.get(&n).is_some_and(|l| l.url == url && l.sheet == sheet) {
            return;
        }
        self.doc.forget_sheet(n);
        self.styles.links.insert(n, LinkLoad { url: url.clone(), more: Vec::new(), sheet, settled: false });
        self.requests.push(HostRequest::LoadSheet { url });
    }

    /// Starts the page's own links (the parser's), once.
    pub fn check_links(&mut self) {
        let links: Vec<NodeId> =
            self.doc.descendants(Document::ROOT).filter(|&n| self.doc.element(n).is_some_and(|e| &*e.name == "link")).collect();
        for n in links {
            self.check_link(n);
        }
    }

    /// A stylesheet settled: the links that wait for it, whose events are now due.
    pub fn sheet_settled(&mut self, url: &str) -> Vec<NodeId> {
        self.sheet_generation += 1;
        let mut due: Vec<NodeId> = Vec::new();
        for (n, l) in &mut self.styles.links {
            if l.url == url && !l.settled {
                if let Some(next) = l.more.pop() {
                    self.requests.push(HostRequest::LoadSheet { url: next.clone() });
                    l.url = next;
                    continue;
                }
                l.settled = true;
                due.push(*n);
            }
        }
        due.sort();
        due
    }

    pub fn set_sheet_source(&mut self, source: Arc<dyn SheetSource>) {
        self.styles.source = Some(source);
        self.sheet_generation += 1;
    }

    /// The files of a loaded sheet, asking the browser the first time.
    fn sheet_parts(&mut self, url: &str) -> Option<Arc<Vec<SheetPart>>> {
        if let Some(p) = self.styles.store.parts(url) {
            return Some(p);
        }
        let parts = self.styles.source.as_ref()?.parts(url)?;
        self.styles.store.insert(url, Some(parts.to_vec()));
        self.styles.store.parts(url)
    }

    /// The document's rules as they are now.
    fn resolver(&mut self) -> &Resolver {
        let media = self.media();
        let generation = self.sheet_generation;
        if !self.styles.resolver.as_ref().is_some_and(|(g, m, _)| *g == generation && *m == media) {
            let mut found = self.styles.store.assemble(&self.doc, &self.loaded_from, &media);
            let mut loaded = false;
            for u in std::mem::take(&mut found.missing) {
                loaded |= self.sheet_parts(u.as_str()).is_some();
            }
            if loaded {
                found = self.styles.store.assemble(&self.doc, &self.loaded_from, &media);
            }
            self.styles.selected_attributes = oxide_css::dependence::selected_attributes(&found.sheets);
            self.styles.asks_containers = oxide_css::dependence::asks_for_containers(&found.sheets);
            let mut resolver = Resolver::new(&self.doc, found.sheets, media);
            resolver.sizes = self.styles.sizes.clone();
            self.styles.resolver = Some((generation, media, resolver));
            self.styles.done_for = None;
        }
        &self.styles.resolver.as_ref().expect("just made").2
    }

    /// Whether rules may select on `attr` (`true` too while the rules aren't known).
    pub fn attribute_restyles(&self, attr: &str) -> bool {
        let current = self.styles.resolver.as_ref().is_some_and(|(g, ..)| *g == self.sheet_generation);
        !current || self.styles.selected_attributes.contains(&oxide_html::Atom::from(attr))
    }

    /// The document's stylesheets as they are now.
    pub fn sheets_now(&mut self) -> &[oxide_css::Stylesheet] {
        self.resolver().sheets()
    }

    /// Every element's style in the document as it is now.
    pub fn all_styles(&mut self) -> Arc<oxide_css::Styles> {
        let (doc, sheets) = (Arc::new(self.doc.clone()), self.sheet_generation);
        self.styles_of(doc, self.estate, sheets)
    }

    /// Every element's style in a document of a moment ago, with the sheets of then.
    pub fn styles_of(&mut self, now: Arc<Document>, state: ElementState, sheets: u64) -> Arc<oxide_css::Styles> {
        self.resolver();
        let media = self.media();
        let then = (sheets != self.sheet_generation).then(|| self.styles.store.assemble(&now, &self.loaded_from, &media).sheets);
        let Styles { resolver, all, restyler, sizes, .. } = &mut self.styles;
        restyler.sizes = sizes.clone();
        let sheets: Vec<_> = then.as_deref().unwrap_or_else(|| resolver.as_ref().expect("just made").2.sheets()).iter().collect();
        let ctx = StyleContext { media, state };
        let styles = Arc::new(match all.take() {
            Some((doc, styles)) => restyler.restyle(&doc, &styles, &now, &sheets, &ctx),
            None => restyler.style(&now, &sheets, &ctx),
        });
        *all = Some((now, styles.clone()));
        styles
    }

    /// A layout has told how large the containers in the page are.
    pub fn containers_are(&mut self, sizes: Sizes) {
        if sizes == *self.styles.sizes {
            return;
        }
        let first = self.styles.sizes.is_empty();
        let sizes = Arc::new(sizes);
        if let Some((.., r)) = &mut self.styles.resolver {
            r.sizes = sizes.clone();
        }
        self.styles.sizes = sizes;
        self.styles.done_for = None;
        if first {
            // Nothing was seen in them before.
            self.forget_look();
        }
    }

    /// What works styles out for the whole document.
    pub fn restyler(&mut self) -> &mut Restyler {
        &mut self.styles.restyler
    }

    /// Every element's style, now that a layout has been made of them.
    pub fn styled(&mut self, styles: Arc<oxide_css::Styles>) {
        self.containers_are((*styles.sizes).clone());
        self.looked_at(&styles);
        if let Some(all) = &mut self.styles.all {
            all.1 = styles;
        }
    }

    /// What layout made of `id`, as far as property `name` goes by it.
    fn used(&mut self, id: NodeId, style: &ComputedStyle, name: &str) -> Used {
        use oxide_css::serialize::goes_by_layout;
        use oxide_css::style::{Display, Position};
        let mut used = Used::default();
        // The properties that say `auto` for items only.
        let min = matches!(name, "min-width" | "min-height" | "min-inline-size" | "min-block-size");
        if min || goes_by_layout(style, name) {
            let mut around = self.doc.flat_parent(id);
            let mut up = None;
            while let Some(n) = around {
                let display = self.styles.style(&self.doc, self.estate, n).map(|s| s.display);
                up = up.or(display.filter(|d| *d != Display::Contents));
                used.hidden |= display == Some(Display::None);
                around = self.doc.flat_parent(n).filter(|_| min && !used.hidden || up.is_none());
            }
            used.item = matches!(up, Some(Display::Flex | Display::InlineFlex | Display::Grid | Display::InlineGrid));
        }
        if !goes_by_layout(style, name) {
            return used;
        }
        self.bring_up_to_date(id, name == "height");
        let Some(own) = self.box_now(id) else { return used };
        used.size = Some((own.w, own.h));
        if name.starts_with("grid-template") {
            used.tracks = self.laid_now().tracks(id);
            return used;
        }
        // The containing block.
        let mut around = Some(id);
        let block = loop {
            around = around.and_then(|n| self.doc.flat_parent(n)).filter(|n| self.doc.element(*n).is_some());
            let Some(n) = around else {
                break oxide_layout::Rect::new(0.0, 0.0, self.viewport.0, self.viewport.1);
            };
            let (Some(s), Some(b)) = (self.styles.style(&self.doc, self.estate, n), self.box_now(n)) else { continue };
            let bw = &s.border_width;
            let inner = |l: f32, t: f32, r: f32, bo: f32| {
                oxide_layout::Rect::new(b.x + l, b.y + t, (b.w - l - r).max(0.0), (b.h - t - bo).max(0.0))
            };
            if matches!(style.position, Position::Absolute | Position::Fixed) {
                if s.is_transformed() || style.position == Position::Absolute && s.position != Position::Static {
                    break inner(bw.left, bw.top, bw.right, bw.bottom);
                }
            } else if !matches!(s.display, Display::Inline | Display::Contents) {
                // (Shares are of the width around that one, which is about as wide.)
                let pad = |p: oxide_css::values::LengthPercentage| p.resolve(b.w);
                let p = &s.padding;
                break inner(bw.left + pad(p.left), bw.top + pad(p.top), bw.right + pad(p.right), bw.bottom + pad(p.bottom));
            }
        };
        used.container = Some((block.w, block.h));
        used.gaps = Some([own.y - block.y, block.right() - own.right(), block.bottom() - own.bottom(), own.x - block.x]);
        used
    }

    pub fn computed(&mut self, id: NodeId, pseudo: &str, name: &str) -> Option<String> {
        self.resolver();
        if self.styles.asks_containers {
            // Styles go by how large things are now.
            self.lay_out_for_styles();
        }
        let looked = self.look();
        self.resolver();
        let now = (self.generation, self.estate);
        if self.styles.done_for != Some(now) {
            self.styles.done = Resolved::default();
            self.styles.done_for = Some(now);
        }
        let style = match pseudo {
            "" => self.styles.style(&self.doc, self.estate, id)?,
            p => {
                let Styles { resolver, done, .. } = &mut self.styles;
                resolver.as_ref()?.2.pseudo(&self.doc, self.estate, done, id, p == "before")?
            }
        };
        let used = if pseudo.is_empty() {
            self.used(id, &style, name)
        } else {
            Used { container: self.box_now(id).map(|b| (b.w, b.h)), ..Used::default() }
        };
        let part = match pseudo {
            "" => Part::Element,
            "before" => Part::Before,
            _ => Part::After,
        };
        let moving = self.moving_style(looked.as_ref(), Target { node: id, part }, &style);
        let style = moving.as_deref().unwrap_or(&style);
        if name == "content" && !pseudo.is_empty() && style.content.is_none() {
            return Some("none".into());
        }
        property(style, name, &used)
    }
}

/// `computed(id, pseudo, property)`: a computed value (`null`: none, or no such element).
fn computed(c: &mut Call) -> Result<Value> {
    let (pseudo, name) = (c.str(1)?, c.str(2)?);
    if !matches!(&*pseudo, "" | "before" | "after") {
        return Ok(Value::Null);
    }
    Ok(on_node(c, None, |st, id| st.computed(id, &pseudo, &name)).into())
}

fn computed_names(_: &mut Call) -> Result<Value> {
    Ok(Value::list(PROPERTIES.iter().copied()))
}

/// `counterStyle(text)` → [[descriptor, value], …], those that make sense.
fn counter_style(c: &mut Call) -> Result<Value> {
    let all = oxide_css::counters::descriptors(&c.str(0)?);
    Ok(Value::list(all.into_iter().map(|(n, v)| Value::list([Value::from(n), Value::from(v)]))))
}

/// `counterStyleName(text)`: the name an `@counter-style` has, or null if it can't.
fn counter_style_name(c: &mut Call) -> Result<Value> {
    Ok(oxide_css::counters::rule_name(&oxide_css::parser::parse_values(&c.str(0)?)).into())
}

/// `cssRules(text, nested)` → [[prelude, block | null], …].
fn css_rules(c: &mut Call) -> Result<Value> {
    let css = c.str(0)?;
    let rules = oxide_css::cssom::split_rules(&css, c.truthy(1));
    // An `@counter-style` needs a name it may have.
    let there = |r: &oxide_css::cssom::RawRule<'_>| match r.prelude.get(.."@counter-style".len()) {
        Some(at) if at.eq_ignore_ascii_case("@counter-style") => {
            oxide_css::counters::rule_name(&oxide_css::parser::parse_values(&r.prelude[at.len()..])).is_some()
        }
        _ => true,
    };
    Ok(Value::list(rules.into_iter().filter(there).map(|r| Value::list([Value::from(r.prelude), r.block.into()]))))
}

fn style_text(c: &mut Call) -> Result<Value> {
    Ok(on_node(c, String::new(), |st, id| st.doc.style_text(id).into_owned()).into())
}

/// `setSheetText(id, css)`: a script changed the rules of a `<style>` or `<link>`.
fn set_sheet_text(c: &mut Call) -> Result<Value> {
    let css = c.str(1)?;
    on_node(c, (), |st, id| {
        st.doc.set_style_text(id, &css);
        st.script_changed_sheets();
        st.touch();
    });
    Ok(Value::Undefined)
}

/// `setConstructedSheet(id, css)`.
fn set_constructed_sheet(c: &mut Call) -> Result<Value> {
    let css = c.str(1)?;
    if let Some(id) = c.num(0) {
        with(|st| {
            st.doc.set_constructed_sheet(id as u32, &css);
            st.script_changed_sheets();
            st.touch();
        });
    }
    Ok(Value::Undefined)
}

/// `setAdoptedSheets(root, [id, …])`.
fn set_adopted_sheets(c: &mut Call) -> Result<Value> {
    let sheets: Vec<u32> = c.nums(1)?.into_iter().map(|n| n as u32).collect();
    on_node(c, (), |st, id| {
        st.doc.set_adopted_sheets(id, sheets);
        st.script_changed_sheets();
        st.touch();
    });
    Ok(Value::Undefined)
}

/// `sheetOwners(root)`: the `<style>`s and `<link>`s of a tree, in order.
fn sheet_owners(c: &mut Call) -> Result<Value> {
    let found: Vec<NodeId> = on_node(c, Vec::new(), |st, root| {
        st.doc.descendants(root).filter(|&n| st.doc.element(n).is_some_and(|e| matches!(&*e.name, "style" | "link"))).collect()
    });
    Ok(ids(found))
}

/// `linkSheet(id)`: the URL of the stylesheet a `<link>` has loaded, or `null`.
fn link_sheet(c: &mut Call) -> Result<Value> {
    let url = on_node(c, None, |st, id| {
        st.check_link(id);
        let l = st.styles.links.get(&id).filter(|l| l.sheet)?;
        let (url, settled) = (l.url.clone(), l.settled);
        // Not settled as far as events go, but the page may well have loaded with it.
        (settled || st.sheet_parts(&url).is_some()).then_some(url)
    });
    Ok(url.into())
}

/// `awaitImports(id)`: whether a `<style>` imports anything. If so, its `load` event comes
/// with the last of that ([`State::sheet_settled`]).
fn await_imports(c: &mut Call) -> Result<Value> {
    let waits = on_node(c, false, |st, id| {
        let text = st.doc.text_content(id);
        if !text.contains("@import") || !st.doc.is_connected(id) {
            return false;
        }
        let base = base_url(&st.doc, &st.loaded_from);
        let sheet = oxide_css::parse_stylesheet(&text);
        let mut more: Vec<String> = sheet.imports().filter_map(|i| base.join(i.url).ok()).map(String::from).collect();
        let Some(url) = more.pop() else { return false };
        st.requests.push(HostRequest::LoadSheet { url: url.clone() });
        st.styles.links.insert(id, LinkLoad { url, more, sheet: false, settled: false });
        true
    });
    Ok(waits.into())
}

/// `sheetText(url)` → [base, text] of a loaded sheet, without what it imports.
fn sheet_text(c: &mut Call) -> Result<Value> {
    let url = c.str(0)?;
    let part = with(|st| st.sheet_parts(&url)?.last().map(|p| [p.base.clone(), p.text.to_string()]));
    Ok(part.map(Value::list).into())
}

/// `mediaText(query)`: a media query list as the CSSOM writes it.
fn media_text(c: &mut Call) -> Result<Value> {
    Ok(MediaList::parse(&parse_values(&c.str(0)?)).to_css().into())
}

/// `fontFaces()` → the page's `@font-face` rules as [[descriptor, value, …], …].
fn font_faces(_: &mut Call) -> Result<Value> {
    fn walk(rules: &[Rule], out: &mut Vec<Value>) {
        for r in rules {
            if let Rule::FontFace(d) = r {
                out.push(Value::list(d.iter().flat_map(|d| [d.name.clone(), to_css(&d.value).trim().to_string()])));
            }
            walk(r.inside(), out);
        }
    }
    Ok(with(|st| {
        let media = st.media();
        let mut out = Vec::new();
        for s in st.resolver().sheets().iter().filter(|s| s.applies(&media)) {
            walk(&s.rules, &mut out);
        }
        Value::List(out)
    }))
}

/// `isChecked(id)`, and `setChecked(id, on | null)`: `null` is the attribute's default.
fn is_checked(c: &mut Call) -> Result<Value> {
    Ok(on_node(c, false, |st, id| st.doc.is_checked(id)).into())
}

fn set_checked(c: &mut Call) -> Result<Value> {
    let on = c.opt_str(1)?.map(|_| c.truthy(1));
    on_node(c, (), |st, id| {
        let was = st.doc.is_checked(id);
        st.doc.set_checked(id, on);
        if st.doc.is_checked(id) != was {
            st.touch();
        }
    });
    Ok(Value::Undefined)
}

/// `baseUrl()`.
fn base(_: &mut Call) -> Result<Value> {
    Ok(with(|st| st.base().to_string()).into())
}

pub(crate) const NATIVES: &[(&str, Native, usize)] = &[
    ("computed", computed, 3),
    ("computedNames", computed_names, 0),
    ("cssRules", css_rules, 2),
    ("counterStyle", counter_style, 1),
    ("counterStyleName", counter_style_name, 1),
    ("styleText", style_text, 1),
    ("setSheetText", set_sheet_text, 2),
    ("setConstructedSheet", set_constructed_sheet, 2),
    ("setAdoptedSheets", set_adopted_sheets, 2),
    ("sheetOwners", sheet_owners, 1),
    ("linkSheet", link_sheet, 1),
    ("awaitImports", await_imports, 1),
    ("sheetText", sheet_text, 1),
    ("mediaText", media_text, 1),
    ("fontFaces", font_faces, 0),
    ("isChecked", is_checked, 1),
    ("setChecked", set_checked, 2),
    ("baseUrl", base, 0),
];
