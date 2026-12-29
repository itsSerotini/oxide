//! Styles of single elements on demand (`getComputedStyle`): the same cascade as
//! [`compute_styles`](super::compute_styles), run only for an element and its ancestors.

use super::*;

/// A document's rules, indexed once and used for many elements.
pub struct Resolver {
    /// Borrows from the two fields below, which are never changed or handed out.
    pub(super) scopes: Scopes<'static>,
    pub(super) sheets: Arc<Vec<Stylesheet>>,
    pub(super) shadow: Arc<ShadowSheets>,
    pub(super) media: crate::media::MediaContext,
    pub(super) has_doctype: bool,
    /// The custom properties before any is set.
    pub(super) unset: Arc<CustomProperties>,
    /// How large containers are ([`crate::container`]).
    pub sizes: Arc<Sizes>,
}

/// Computed styles of the elements asked about, and of their ancestors. Good until the
/// document, its sheets or the element state change.
#[derive(Default)]
pub struct Resolved(HashMap<NodeId, Arc<ComputedStyle>>);

impl Resolver {
    /// `sheets` are the document's own, in cascade order; shadow trees bring theirs.
    pub fn new(doc: &Document, sheets: Vec<Stylesheet>, media: crate::media::MediaContext) -> Self {
        Self::over(doc, Arc::new(sheets), Arc::new(shadow_sheets(doc)), media)
    }

    pub(super) fn over(doc: &Document, sheets: Arc<Vec<Stylesheet>>, shadow: Arc<ShadowSheets>, media: crate::media::MediaContext) -> Self {
        // SAFETY: the references point into the heap allocations of the two `Arc`s, which
        // this struct keeps, unchanged, for as long as `scopes` lives; moving the struct
        // doesn't move them. `scopes` is private, and no method returns anything that
        // borrows from it for longer than `&self`.
        let (s, h): (&'static Vec<Stylesheet>, &'static ShadowSheets) = unsafe { (&*Arc::as_ptr(&sheets), &*Arc::as_ptr(&shadow)) };
        let refs: Vec<&'static Stylesheet> = s.iter().collect();
        let scopes = Scopes::new(doc, &refs, &StyleContext { media, ..Default::default() }, h);
        let pick = |r: &Rule| if let Rule::Property(name, p) = r { Some((name.clone(), p.clone())) } else { None };
        let registered = Some(named(sheets.iter(), &media, pick)).filter(|r| !r.is_empty());
        let unset = Arc::new(CustomProperties::with(registered.map(Arc::new)));
        Resolver { scopes, sheets, shadow, media, has_doctype: doc.has_doctype, unset, sizes: Arc::default() }
    }

    /// What the root element inherits from.
    pub(super) fn initial(&self, ctx: &StyleContext) -> Arc<ComputedStyle> {
        Arc::new(ComputedStyle { font_size: ctx.media.font_size, custom: self.unset.clone(), ..ComputedStyle::initial() })
    }

    /// The document's own sheets, in cascade order.
    pub fn sheets(&self) -> &[Stylesheet] {
        &self.sheets
    }

    fn ctx(&self, state: ElementState) -> StyleContext {
        StyleContext { state, media: self.media }
    }

    /// The styles of the whole document, as [`compute_styles`](super::compute_styles) has them.
    pub fn styles(&self, doc: &Document, state: ElementState) -> Styles {
        let ctx = self.ctx(state);
        let mut styles = restyle::style_all(doc, self, &ctx);
        style_top_layer(doc, &self.sheets.iter().collect::<Vec<_>>(), &ctx, &self.shadow, &mut styles);
        styles
    }

    /// The computed style of `id` (`None`: not an element of the page).
    pub fn style(&self, doc: &Document, state: ElementState, done: &mut Resolved, id: NodeId) -> Option<Arc<ComputedStyle>> {
        if !doc.is_connected(id) || doc.element(id).is_none() {
            return None;
        }
        let ctx = self.ctx(state);
        let mut chain = Vec::new();
        let mut next = Some(id);
        while let Some(n) = next {
            if done.0.contains_key(&n) {
                break;
            }
            chain.push(n);
            next = style_parent(doc, n);
        }
        let initial = self.initial(&ctx);
        for n in chain.into_iter().rev() {
            let e = doc.element(n)?;
            let mut rules = SmallVec::new();
            self.scopes.candidates(doc, &ctx.state, (n, &Ancestors::UNKNOWN), 0, &mut rules);
            let inline = e.attr("style").map(parse_style_attribute).unwrap_or_default();
            let m = Matched { rules: rules.to_vec(), inline, hints: presentational_hints(doc, n) };
            let parent = style_parent(doc, n).and_then(|p| done.0.get(&p).cloned()).unwrap_or_else(|| initial.clone());
            let is_root = doc.node(n).parent == Some(Document::ROOT);
            let mut style = cascade_one(&m, &parent, is_root, self.root_font_size(doc, done), &ctx, &AtomicUsize::new(MAX_CUSTOM));
            make_container(&mut style, n, &self.sizes);
            done.0.insert(n, Arc::new(style));
        }
        done.0.get(&id).cloned()
    }

    /// The style of `id`'s `::before` (or `::after`), whether or not it shows.
    pub fn pseudo(&self, doc: &Document, state: ElementState, done: &mut Resolved, id: NodeId, before: bool) -> Option<Arc<ComputedStyle>> {
        let parent = self.style(doc, state, done, id)?;
        let ctx = self.ctx(state);
        let mut rules = SmallVec::new();
        self.scopes.candidates(doc, &ctx.state, (id, &Ancestors::UNKNOWN), if before { 1 } else { 2 }, &mut rules);
        let m = Matched { rules: rules.to_vec(), inline: Vec::new(), hints: Vec::new() };
        Some(Arc::new(cascade_one(&m, &parent, false, self.root_font_size(doc, done), &ctx, &AtomicUsize::new(MAX_CUSTOM))))
    }

    fn root_font_size(&self, doc: &Document, done: &Resolved) -> f32 {
        doc.document_element().and_then(|r| done.0.get(&r)).map_or(16.0, |s| s.font_size)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Whatever the full cascade says, asking for one element says too.
    #[test]
    fn agrees_with_the_full_cascade() {
        let mut doc = oxide_html::parse(
            "<!doctype html><html><body class=a><div id=d style='padding: 2em'><p>x <b>y</b></p></div>
             <table bgcolor=red><tr><td>z</table></body></html>",
        );
        let host = doc.find_element("div").unwrap();
        let root = doc.attach_shadow(host);
        doc.set_inner_html(
            root,
            "<style>:host { color: rgb(1, 2, 3) } ::slotted(p) { font-size: 2em } i { width: 1rem }</style><i>s</i><slot></slot>",
        );
        let css = parse_stylesheet(
            "html { font-size: 20px } .a { font-size: 1.5rem; --x: 3px } b { margin-left: var(--x); width: 50vw } p::before { content: 'q'; color: red }",
        );
        let ctx = StyleContext::default();
        let all = compute_styles(&doc, &[&css], &ctx);
        let r = Resolver::new(&doc, vec![css.clone()], ctx.media);
        let mut done = Resolved::default();
        // Deepest first, so ancestors come from the chain walk.
        for i in (0..doc.len() as u32).rev().map(NodeId) {
            if doc.element(i).is_none() || !doc.is_connected(i) {
                continue;
            }
            let one = r.style(&doc, ctx.state, &mut done, i).unwrap();
            if let Some(want) = all.get(i) {
                assert_eq!(format!("{want:?}"), format!("{one:?}"), "node {i:?}");
            }
        }
        let again = r.styles(&doc, ctx.state);
        assert!((0..doc.len() as u32).map(NodeId).all(|n| format!("{:?}", all.get(n)) == format!("{:?}", again.get(n))));
        let p = doc.find_element("p").unwrap();
        let before = r.pseudo(&doc, ctx.state, &mut done, p, true).unwrap();
        assert_eq!(before.color, all.before(p).unwrap().color);
        let loose = doc.create_element("div");
        assert!(r.style(&doc, ctx.state, &mut done, loose).is_none());
    }
}
