//! DOM mutation (for scripts) and serialisation (`innerHTML`/`outerHTML`).
//!
//! Node ids stay stable: removed nodes are only detached, so ids held by script
//! wrappers remain valid and can be re-inserted.

use std::fmt::Write as _;

use smallvec::SmallVec;

use crate::svg_names;
use crate::dom::{Atom, Attr, Document, ElementData, NodeData, NodeId};
use crate::tree_builder::{Ns, TreeBuilder};

pub fn is_void(n: &str) -> bool {
    matches!(n, "area" | "base" | "br" | "col" | "embed" | "hr" | "img" | "input" | "link" | "meta" | "param" | "source" | "track" | "wbr")
}

impl Document {
    /// Whether `ancestor` is `node` or one of its ancestors.
    pub fn is_inclusive_ancestor(&self, ancestor: NodeId, node: NodeId) -> bool {
        ancestor == node || self.ancestors(node).any(|a| a == ancestor)
    }

    /// Whether the node is reachable from the document root (shadow trees count when
    /// their host is).
    pub fn is_connected(&self, node: NodeId) -> bool {
        if self.has_shadow_roots() {
            return self.is_shadow_connected(node);
        }
        node == Document::ROOT || self.ancestors(node).any(|a| a == Document::ROOT)
    }

    /// Detaches `node` from its parent (no-op if already detached).
    pub fn detach(&mut self, node: NodeId) {
        let n = &self.nodes[node.index()];
        let (parent, prev, next) = (n.parent, n.prev_sibling, n.next_sibling);
        let Some(parent) = parent else { return };
        match prev {
            Some(p) => self.nodes[p.index()].next_sibling = next,
            None => self.nodes[parent.index()].first_child = next,
        }
        match next {
            Some(nx) => self.nodes[nx.index()].prev_sibling = prev,
            None => self.nodes[parent.index()].last_child = prev,
        }
        let n = &mut self.nodes[node.index()];
        n.parent = None;
        n.prev_sibling = None;
        n.next_sibling = None;
    }

    /// Inserts `child` into `parent` before `reference` (append when `None`). Moves the
    /// child if it is already in the tree. Returns false for a hierarchy error.
    pub fn insert_before(&mut self, parent: NodeId, child: NodeId, reference: Option<NodeId>) -> bool {
        if self.is_host_including_ancestor(child, parent) || child == Document::ROOT || self.shadow_host(child).is_some() {
            return false;
        }
        if let Some(r) = reference {
            if self.node(r).parent != Some(parent) {
                return false;
            }
            if r == child {
                return true;
            }
        }
        self.detach(child);
        match reference {
            None => self.append(parent, child),
            Some(r) => {
                let prev = self.nodes[r.index()].prev_sibling;
                {
                    let c = &mut self.nodes[child.index()];
                    c.parent = Some(parent);
                    c.prev_sibling = prev;
                    c.next_sibling = Some(r);
                }
                self.nodes[r.index()].prev_sibling = Some(child);
                match prev {
                    Some(p) => self.nodes[p.index()].next_sibling = Some(child),
                    None => self.nodes[parent.index()].first_child = Some(child),
                }
            }
        }
        true
    }

    /// Removes every child of `node`.
    pub fn clear_children(&mut self, node: NodeId) {
        while let Some(c) = self.node(node).first_child {
            self.detach(c);
        }
    }

    pub fn create_element(&mut self, name: &str) -> NodeId {
        self.create(NodeData::Element(ElementData::new(Atom::from(name.to_ascii_lowercase()), SmallVec::new())))
    }

    pub fn create_text(&mut self, text: &str) -> NodeId {
        self.create(NodeData::Text(text.to_string()))
    }

    /// Sets an attribute, keeping the cached `id` and class list in sync.
    pub fn set_attr(&mut self, node: NodeId, name: &str, value: &str) {
        let NodeData::Element(e) = &mut self.nodes[node.index()].data else { return };
        let name = name.to_ascii_lowercase();
        match e.attrs.iter_mut().find(|a| *a.name == name) {
            Some(a) => a.value = value.to_string(),
            None => e.attrs.push(Attr { name: Atom::from(name.as_str()), value: value.to_string() }),
        }
        sync_cached(e, &name);
    }

    pub fn remove_attr(&mut self, node: NodeId, name: &str) {
        let NodeData::Element(e) = &mut self.nodes[node.index()].data else { return };
        let name = name.to_ascii_lowercase();
        e.attrs.retain(|a| *a.name != *name);
        sync_cached(e, &name);
    }

    /// Replaces a text or comment node's data.
    pub fn set_data(&mut self, node: NodeId, data: &str) {
        match &mut self.nodes[node.index()].data {
            NodeData::Text(t) | NodeData::Comment(t) => *t = data.to_string(),
            _ => {}
        }
    }

    /// `textContent = …`: replaces the children with one text node (or sets the data).
    pub fn set_text_content(&mut self, node: NodeId, text: &str) {
        if matches!(self.node(node).data, NodeData::Text(_) | NodeData::Comment(_)) {
            self.set_data(node, text);
            return;
        }
        self.clear_children(node);
        if !text.is_empty() {
            let t = self.create_text(text);
            self.append(node, t);
        }
    }

    /// Deep-copies `src_node` from `src` into this document (detached). Returns the copy.
    pub fn import(&mut self, src: &Document, src_node: NodeId) -> NodeId {
        let copy = self.create(src.node(src_node).data.clone());
        // What is still to be copied, and where to. (Scripts nest as deep as they like.)
        let mut todo: Vec<(NodeId, NodeId)> = src.children(src_node).map(|c| (c, copy)).collect();
        todo.reverse();
        while let Some((n, parent)) = todo.pop() {
            let c = self.create(src.node(n).data.clone());
            self.append(parent, c);
            let at = todo.len();
            todo.extend(src.children(n).map(|k| (k, c)));
            todo[at..].reverse();
        }
        copy
    }

    /// Deep clone within this document (`cloneNode(true)`), or shallow.
    pub fn clone_node(&mut self, node: NodeId, deep: bool) -> NodeId {
        let copy = self.create(self.node(node).data.clone());
        let mut todo: Vec<(NodeId, NodeId)> = if deep { self.children(node).map(|c| (c, copy)).collect() } else { Vec::new() };
        todo.reverse();
        while let Some((n, parent)) = todo.pop() {
            let c = self.create(self.node(n).data.clone());
            self.append(parent, c);
            let kids: Vec<NodeId> = self.children(n).collect();
            todo.extend(kids.into_iter().rev().map(|k| (k, c)));
        }
        copy
    }

    /// `innerHTML = …`: parses `html` as the content of this element and replaces the
    /// children. A script's or stylesheet's code is text, whatever `<` it has in it.
    pub fn set_inner_html(&mut self, node: NodeId, html: &str) {
        let name = self.element(node).map(|e| e.name.clone());
        let ns = self.namespace(node);
        let text = match name.as_deref() {
            Some("script" | "style" | "xmp" | "iframe" | "noembed" | "noframes" | "noscript" | "plaintext") if ns == Ns::Html => {
                Some(html.to_string())
            }
            Some("textarea" | "title") if ns == Ns::Html => {
                let mut s = String::with_capacity(html.len());
                crate::tokenizer::push_decoded(&mut s, html, false);
                Some(s)
            }
            _ => None,
        };
        if let Some(text) = text {
            self.clear_children(node);
            if !text.is_empty() {
                let t = self.create_text(&text);
                self.append(node, t);
            }
            return;
        }
        let context = match name.as_deref() {
            // A document fragment, which stands for a template's contents: any element may
            // be at its top.
            Some("oxide-fragment") => "template",
            Some(n) => n,
            None => "body",
        };
        let frag = TreeBuilder::fragment(context, ns).run(crate::tokenizer::Tokenizer::new(html));
        self.clear_children(node);
        let Some(body) = frag.document_element() else { return };
        let kids: Vec<NodeId> = frag.children(body).collect();
        for k in kids {
            let c = self.import(&frag, k);
            self.append(node, c);
        }
    }

    /// The namespace of an element, which its ancestors tell.
    fn namespace(&self, node: NodeId) -> Ns {
        let mut at = Some(node);
        while let Some(n) = at {
            match self.element(n).map(|e| &*e.name) {
                Some("svg") => return Ns::Svg,
                Some("math") => return Ns::MathMl,
                Some("foreignobject") if n != node => return Ns::Html,
                _ => at = self.node(n).parent,
            }
        }
        Ns::Html
    }

    /// Serialises a node's children (`innerHTML`) or the node itself (`outerHTML`).
    pub fn serialize(&self, node: NodeId, include_self: bool) -> String {
        let mut out = String::new();
        if include_self {
            self.serialize_into(node, &mut out);
        } else {
            let raw = self.element(node).is_some_and(|e| is_raw(&e.name));
            for c in self.children(node) {
                match self.node(c).text() {
                    Some(t) if raw => out.push_str(t),
                    _ => self.serialize_into(c, &mut out),
                }
            }
        }
        out
    }

    /// An attribute's name as SVG writes it, if the element is of it.
    pub fn attribute_name<'a>(&self, n: NodeId, name: &'a str) -> &'a str {
        let own = svg_names::attribute(name);
        let is_svg = |n: NodeId| self.element(n).is_some_and(|e| &*e.name == "svg");
        if own != name && std::iter::successors(Some(n), |n| self.node(*n).parent).any(is_svg) { own } else { name }
    }

    fn serialize_into(&self, node: NodeId, out: &mut String) {
        enum Step {
            Open(NodeId),
            Close(NodeId),
        }
        let mut todo = vec![Step::Open(node)];
        while let Some(step) = todo.pop() {
            let n = match step {
                Step::Open(n) => n,
                Step::Close(n) => {
                    if let Some(e) = self.element(n) {
                        let _ = write!(out, "</{}>", svg_names::tag(&e.name));
                    }
                    continue;
                }
            };
            let raw = match &self.node(n).data {
                NodeData::Element(e) => {
                    let _ = write!(out, "<{}", svg_names::tag(&e.name));
                    for a in &e.attrs {
                        let v = a.value.replace('&', "&amp;").replace('"', "&quot;").replace('\u{a0}', "&nbsp;");
                        let _ = write!(out, " {}=\"{v}\"", self.attribute_name(n, &a.name));
                    }
                    out.push('>');
                    if is_void(&e.name) {
                        continue;
                    }
                    todo.push(Step::Close(n));
                    is_raw(&e.name)
                }
                NodeData::Text(t) => {
                    out.push_str(&t.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('\u{a0}', "&nbsp;"));
                    continue;
                }
                NodeData::Comment(c) => {
                    let _ = write!(out, "<!--{c}-->");
                    continue;
                }
                NodeData::Doctype { name, .. } => {
                    let _ = write!(out, "<!DOCTYPE {name}>");
                    continue;
                }
                NodeData::Document => false,
            };
            if raw {
                self.children(n).filter_map(|c| self.node(c).text()).for_each(|t| out.push_str(t));
            } else {
                let at = todo.len();
                todo.extend(self.children(n).map(Step::Open));
                todo[at..].reverse();
            }
        }
    }
}

/// Elements whose text is taken as it stands: `&` and `<` mean nothing in it.
fn is_raw(name: &str) -> bool {
    matches!(name, "script" | "style" | "xmp" | "iframe" | "noembed" | "noframes" | "noscript" | "plaintext")
}

fn sync_cached(e: &mut ElementData, changed: &str) {
    match changed {
        "id" => e.id = e.attr("id").map(Atom::from),
        "class" => {
            e.classes = e.attr("class").map(|v| v.split_ascii_whitespace().map(Atom::from).collect()).unwrap_or_default();
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use crate::parse;

    #[test]
    fn insert_move_and_remove() {
        let mut d = parse("<ul id=l><li>a</li><li>b</li></ul>");
        let ul = d.find_element("ul").unwrap();
        let lis: Vec<_> = d.elements_by_tag("li").collect();
        // Move "b" before "a".
        assert!(d.insert_before(ul, lis[1], Some(lis[0])));
        assert_eq!(d.serialize(ul, false), "<li>b</li><li>a</li>");
        // Can't insert an ancestor into its descendant.
        assert!(!d.insert_before(lis[0], ul, None));
        d.detach(lis[0]);
        assert_eq!(d.serialize(ul, false), "<li>b</li>");
        assert!(!d.is_connected(lis[0]));
    }

    #[test]
    fn attributes_keep_id_and_classes_in_sync() {
        let mut d = parse("<div></div>");
        let div = d.find_element("div").unwrap();
        d.set_attr(div, "ID", "x");
        d.set_attr(div, "class", "a b");
        let e = d.element(div).unwrap();
        assert_eq!(e.id.as_deref(), Some("x"));
        assert!(e.has_class("b"));
        d.remove_attr(div, "class");
        assert!(d.element(div).unwrap().classes.is_empty());
    }

    #[test]
    fn inner_html_round_trip() {
        let mut d = parse("<div></div>");
        let div = d.find_element("div").unwrap();
        d.set_inner_html(div, "<p class=x>a &amp; <b>b</b></p><br>tail");
        assert_eq!(d.serialize(div, false), "<p class=\"x\">a &amp; <b>b</b></p><br>tail");
        assert_eq!(d.serialize(div, true), "<div><p class=\"x\">a &amp; <b>b</b></p><br>tail</div>");
        d.set_text_content(div, "<plain>");
        assert_eq!(d.serialize(div, false), "&lt;plain&gt;");
        // What a script says is given as it is: pages take it from there to run it.
        d.set_inner_html(div, "<script>a && b < c</script>");
        let script = d.children(div).next().unwrap();
        assert_eq!(d.serialize(script, false), "a && b < c");
        assert_eq!(d.serialize(div, false), "<script>a && b < c</script>");
    }
}
