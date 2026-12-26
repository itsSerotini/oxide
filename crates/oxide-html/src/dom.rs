//! Arena-allocated DOM: nodes live in one `Vec`, linked by 32-bit ids. Tag and attribute
//! names are interned atoms, so name comparisons during selector matching are pointer
//! compares and the tree costs one allocation per text run instead of one per node.

use smallvec::SmallVec;
use std::fmt::Write as _;

pub type Atom = string_cache::DefaultAtom;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Serialize, serde::Deserialize)]
pub struct NodeId(pub u32);

impl NodeId {
    pub fn index(self) -> usize {
        self.0 as usize
    }
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Attr {
    pub name: Atom,
    pub value: String,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ElementData {
    /// Lower-case local name.
    pub name: Atom,
    pub attrs: SmallVec<[Attr; 4]>,
    pub id: Option<Atom>,
    pub classes: SmallVec<[Atom; 4]>,
}

impl ElementData {
    pub fn new(name: Atom, attrs: SmallVec<[Attr; 4]>) -> Self {
        let id = attrs.iter().find(|a| &*a.name == "id").map(|a| Atom::from(a.value.as_str()));
        let classes = attrs
            .iter()
            .find(|a| &*a.name == "class")
            .map(|a| a.value.split_ascii_whitespace().map(Atom::from).collect())
            .unwrap_or_default();
        Self { name, attrs, id, classes }
    }

    pub fn attr(&self, name: &str) -> Option<&str> {
        self.attrs.iter().find(|a| &*a.name == name).map(|a| a.value.as_str())
    }

    pub fn has_class(&self, class: &str) -> bool {
        self.classes.iter().any(|c| &**c == class)
    }
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub enum NodeData {
    Document,
    Doctype { name: String, public_id: String, system_id: String },
    Element(ElementData),
    Text(String),
    Comment(String),
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct Node {
    pub parent: Option<NodeId>,
    pub first_child: Option<NodeId>,
    pub last_child: Option<NodeId>,
    pub prev_sibling: Option<NodeId>,
    pub next_sibling: Option<NodeId>,
    pub data: NodeData,
}

impl Node {
    pub fn element(&self) -> Option<&ElementData> {
        match &self.data {
            NodeData::Element(e) => Some(e),
            _ => None,
        }
    }

    pub fn is_element(&self) -> bool {
        matches!(self.data, NodeData::Element(_))
    }

    pub fn text(&self) -> Option<&str> {
        match &self.data {
            NodeData::Text(t) => Some(t),
            _ => None,
        }
    }
}

/// Reads a document's nodes, as many as a page may have. A few bytes stand for a node, so
/// they are counted as they come.
fn nodes<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<Node>, D::Error> {
    struct Nodes;
    impl<'de> serde::de::Visitor<'de> for Nodes {
        type Value = Vec<Node>;

        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("a document's nodes")
        }

        fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut seq: A) -> Result<Vec<Node>, A::Error> {
            let mut out = Vec::with_capacity(seq.size_hint().unwrap_or(0).min(4096));
            while let Some(n) = seq.next_element()? {
                if out.len() >= MAX_NODES {
                    return Err(serde::de::Error::custom("too many nodes"));
                }
                out.push(n);
            }
            Ok(out)
        }
    }
    d.deserialize_seq(Nodes)
}

/// Most nodes in a document that comes from a page's process.
const MAX_NODES: usize = 4_000_000;

/// A parsed document. Node 0 is always the document node.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct Document {
    #[serde(deserialize_with = "nodes")]
    pub(crate) nodes: Vec<Node>,
    /// Which state of a page's document this is: scripts' changes are published to the
    /// browser as increasing revisions, and layouts say which one they are of.
    #[serde(default)]
    pub revision: u64,
    /// Whether a standards-mode doctype was seen (otherwise: quirks mode).
    pub has_doctype: bool,
    /// Shadow roots by host, and hosts by shadow root (see [`crate::shadow`]).
    #[serde(default)]
    pub(crate) shadows: std::collections::HashMap<NodeId, NodeId>,
    #[serde(default)]
    pub(crate) hosts: std::collections::HashMap<NodeId, NodeId>,
    /// Stylesheets as scripts changed them (see [`crate::sheets`]).
    #[serde(default)]
    pub(crate) script_sheets: std::sync::Arc<crate::sheets::ScriptSheets>,
    /// Controls whose checkedness was set (see [`crate::checked`]).
    #[serde(default)]
    pub(crate) checked: std::collections::HashMap<NodeId, bool>,
    /// See [`crate::checked::flag`].
    pub(crate) flags: std::collections::HashMap<NodeId, u16>,
    /// Text fields whose value was set, and whether that left them empty.
    #[serde(default)]
    pub(crate) blank: std::collections::HashMap<NodeId, bool>,
    /// The custom elements there are.
    #[serde(default)]
    pub(crate) defined: std::collections::HashSet<Atom>,
}

impl Default for Document {
    fn default() -> Self {
        Self::new()
    }
}

impl Document {
    pub const ROOT: NodeId = NodeId(0);

    /// Notes that scripts have defined a custom element.
    pub fn define(&mut self, name: &str) {
        self.defined.insert(Atom::from(name));
    }

    /// Whether there are elements of this name: names with a dash are for scripts to define.
    pub fn is_defined(&self, name: &str) -> bool {
        !name.contains('-') || self.defined.contains(&Atom::from(name))
    }

    pub fn new() -> Self {
        let mut nodes = Vec::with_capacity(1024);
        nodes.push(Node {
            parent: None,
            first_child: None,
            last_child: None,
            prev_sibling: None,
            next_sibling: None,
            data: NodeData::Document,
        });
        Self {
            nodes,
            revision: 0,
            has_doctype: false,
            shadows: Default::default(),
            hosts: Default::default(),
            script_sheets: Default::default(),
            checked: Default::default(),
            flags: Default::default(),
            blank: Default::default(),
            defined: Default::default(),
        }
    }

    /// Checks the tree invariants every reader relies on: ids in range, parent, child
    /// and sibling links that agree with each other, and no cycles. A document from a
    /// renderer process is untrusted and must pass this before the browser walks it.
    pub fn validate(&self) -> Result<(), String> {
        let n = self.nodes.len();
        let ok = |id: Option<NodeId>| id.is_none_or(|i| i.index() < n);
        let root = self.nodes.first().ok_or("no nodes")?;
        if !matches!(root.data, NodeData::Document) || root.parent.is_some() || root.prev_sibling.is_some() || root.next_sibling.is_some() {
            return Err("node 0 is not a detached document node".into());
        }
        for (i, node) in self.nodes.iter().enumerate() {
            let me = NodeId(i as u32);
            if ![node.parent, node.first_child, node.last_child, node.prev_sibling, node.next_sibling].into_iter().all(ok) {
                return Err(format!("node {i} links outside the document"));
            }
            if node.first_child.is_some() != node.last_child.is_some() {
                return Err(format!("node {i} has only one end of its child list"));
            }
            if let Some(c) = node.first_child {
                let c = &self.nodes[c.index()];
                if c.parent != Some(me) || c.prev_sibling.is_some() {
                    return Err(format!("node {i}'s first child doesn't point back"));
                }
            }
            if let Some(c) = node.last_child {
                let c = &self.nodes[c.index()];
                if c.parent != Some(me) || c.next_sibling.is_some() {
                    return Err(format!("node {i}'s last child doesn't point back"));
                }
            }
            if let Some(s) = node.next_sibling {
                let s = &self.nodes[s.index()];
                if s.prev_sibling != Some(me) || s.parent != node.parent {
                    return Err(format!("node {i}'s next sibling doesn't point back"));
                }
            }
            if let Some(s) = node.prev_sibling {
                let s = &self.nodes[s.index()];
                if s.next_sibling != Some(me) || s.parent != node.parent {
                    return Err(format!("node {i}'s previous sibling doesn't point back"));
                }
            }
            if node.parent.is_none() && (node.prev_sibling.is_some() || node.next_sibling.is_some()) {
                return Err(format!("node {i} has siblings but no parent"));
            }
            if node.parent.is_some() && node.prev_sibling.is_none() && self.nodes[node.parent.unwrap().index()].first_child != Some(me) {
                return Err(format!("node {i} is a first child its parent doesn't list"));
            }
        }
        // No cycles: every parent chain ends, and every child list ends at its last child.
        let mut state = vec![0u8; n]; // 0 unseen, 1 on the current chain, 2 known to end
        for start in 0..n {
            let mut chain = Vec::new();
            let mut cur = Some(start);
            while let Some(i) = cur {
                match state[i] {
                    2 => break,
                    1 => return Err(format!("node {i} is its own ancestor")),
                    _ => {}
                }
                state[i] = 1;
                chain.push(i);
                cur = self.nodes[i].parent.map(NodeId::index);
            }
            for i in chain {
                state[i] = 2;
            }
        }
        let mut listed = 0;
        for (i, node) in self.nodes.iter().enumerate() {
            let (mut c, mut steps) = (node.first_child, 0);
            while let Some(id) = c {
                steps += 1;
                listed += 1;
                if steps > n {
                    return Err(format!("node {i}'s child list loops"));
                }
                if self.nodes[id.index()].next_sibling.is_none() && node.last_child != Some(id) {
                    return Err(format!("node {i}'s child list ends before its last child"));
                }
                c = self.nodes[id.index()].next_sibling;
            }
        }
        // Siblings that only link to each other are in no child list.
        if listed != self.nodes.iter().filter(|n| n.parent.is_some()).count() {
            return Err("a node isn't among its parent's children".into());
        }
        self.validate_shadows()?;
        Ok(())
    }

    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.nodes.len() <= 1
    }

    /// The node at `id`; the document node if there is none (an id of another revision).
    pub fn node(&self, id: NodeId) -> &Node {
        self.nodes.get(id.index()).unwrap_or(&self.nodes[0])
    }

    pub fn node_mut(&mut self, id: NodeId) -> &mut Node {
        &mut self.nodes[id.index()]
    }

    pub fn element(&self, id: NodeId) -> Option<&ElementData> {
        self.node(id).element()
    }

    /// Like [`Document::element`], but `None` for an id this document doesn't have
    /// (for ids that come from untrusted input, such as a renderer).
    pub fn get_element(&self, id: NodeId) -> Option<&ElementData> {
        self.nodes.get(id.index()).and_then(Node::element)
    }

    /// Creates a detached node.
    pub fn create(&mut self, data: NodeData) -> NodeId {
        let id = NodeId(self.nodes.len() as u32);
        self.nodes.push(Node { parent: None, first_child: None, last_child: None, prev_sibling: None, next_sibling: None, data });
        id
    }

    pub fn append(&mut self, parent: NodeId, child: NodeId) {
        let last = self.nodes[parent.index()].last_child;
        {
            let c = &mut self.nodes[child.index()];
            c.parent = Some(parent);
            c.prev_sibling = last;
            c.next_sibling = None;
        }
        match last {
            Some(l) => self.nodes[l.index()].next_sibling = Some(child),
            None => self.nodes[parent.index()].first_child = Some(child),
        }
        self.nodes[parent.index()].last_child = Some(child);
    }

    /// Appends text, merging with a preceding text node.
    pub fn append_text(&mut self, parent: NodeId, text: &str) {
        if let Some(last) = self.nodes[parent.index()].last_child
            && let NodeData::Text(t) = &mut self.nodes[last.index()].data
        {
            t.push_str(text);
            return;
        }
        let id = self.create(NodeData::Text(text.to_string()));
        self.append(parent, id);
    }

    pub fn children(&self, id: NodeId) -> Children<'_> {
        Children { doc: self, next: self.node(id).first_child }
    }

    /// Pre-order traversal of `id`'s subtree, excluding `id` itself.
    /// What is below `id`, in tree order. The contents of a `<template>` in there aren't
    /// part of the document, though they are kept as its children.
    pub fn descendants(&self, id: NodeId) -> Descendants<'_> {
        Descendants { doc: self, root: id, next: self.node(id).first_child, contents: false }
    }

    /// [`Self::descendants`], template contents included.
    pub fn descendants_and_contents(&self, id: NodeId) -> Descendants<'_> {
        Descendants { contents: true, ..self.descendants(id) }
    }

    pub fn ancestors(&self, id: NodeId) -> impl Iterator<Item = NodeId> + '_ {
        std::iter::successors(self.node(id).parent, |&p| self.node(p).parent)
    }

    pub fn parent_element(&self, id: NodeId) -> Option<NodeId> {
        self.node(id).parent.filter(|&p| self.node(p).is_element())
    }

    pub fn prev_element_sibling(&self, id: NodeId) -> Option<NodeId> {
        std::iter::successors(self.node(id).prev_sibling, |&s| self.node(s).prev_sibling).find(|&s| self.node(s).is_element())
    }

    pub fn next_element_sibling(&self, id: NodeId) -> Option<NodeId> {
        std::iter::successors(self.node(id).next_sibling, |&s| self.node(s).next_sibling).find(|&s| self.node(s).is_element())
    }

    /// The `<html>` element.
    pub fn document_element(&self) -> Option<NodeId> {
        self.children(Self::ROOT).find(|&c| self.node(c).is_element())
    }

    pub fn find_element(&self, name: &str) -> Option<NodeId> {
        self.descendants(Self::ROOT).find(|&n| self.element(n).is_some_and(|e| &*e.name == name))
    }

    pub fn elements_by_tag<'a>(&'a self, name: &'a str) -> impl Iterator<Item = NodeId> + 'a {
        self.descendants(Self::ROOT).filter(move |&n| self.element(n).is_some_and(|e| &*e.name == name))
    }

    /// Concatenated text of a subtree.
    pub fn text_content(&self, id: NodeId) -> String {
        let mut s = String::new();
        for n in self.descendants(id) {
            if let Some(t) = self.node(n).text() {
                s.push_str(t);
            }
        }
        s
    }

    /// The document title, whitespace-collapsed.
    pub fn title(&self) -> Option<String> {
        let t = self.find_element("title")?;
        let s = self.text_content(t).split_whitespace().collect::<Vec<_>>().join(" ");
        (!s.is_empty()).then_some(s)
    }

    /// An indented tree dump, used by tests and `oxide --dump`.
    pub fn dump(&self) -> String {
        let mut out = String::new();
        self.dump_into(Self::ROOT, 0, &mut out);
        out
    }

    fn dump_into(&self, id: NodeId, depth: usize, out: &mut String) {
        if depth > 2 * crate::tree_builder::MAX_TREE_DEPTH {
            return;
        }
        for c in self.children(id) {
            let pad = "  ".repeat(depth);
            match &self.node(c).data {
                NodeData::Element(e) => {
                    let _ = write!(out, "{pad}<{}", e.name);
                    for a in &e.attrs {
                        let _ = write!(out, " {}=\"{}\"", a.name, a.value);
                    }
                    out.push_str(">\n");
                    self.dump_into(c, depth + 1, out);
                }
                NodeData::Text(t) => {
                    let _ = writeln!(out, "{pad}{t:?}");
                }
                NodeData::Comment(t) => {
                    let _ = writeln!(out, "{pad}<!-- {t} -->");
                }
                NodeData::Doctype { name, .. } => {
                    let _ = writeln!(out, "{pad}<!DOCTYPE {name}>");
                }
                NodeData::Document => {}
            }
        }
    }
}

pub struct Children<'a> {
    doc: &'a Document,
    next: Option<NodeId>,
}

impl Iterator for Children<'_> {
    type Item = NodeId;
    fn next(&mut self) -> Option<NodeId> {
        let n = self.next?;
        self.next = self.doc.node(n).next_sibling;
        Some(n)
    }
}

pub struct Descendants<'a> {
    doc: &'a Document,
    root: NodeId,
    next: Option<NodeId>,
    contents: bool,
}

impl Iterator for Descendants<'_> {
    type Item = NodeId;
    fn next(&mut self) -> Option<NodeId> {
        let n = self.next?;
        let node = self.doc.node(n);
        let inside = |_: &NodeId| self.contents || !matches!(&node.data, NodeData::Element(e) if &*e.name == "template");
        self.next = if let Some(c) = node.first_child.filter(inside) {
            Some(c)
        } else {
            let mut cur = n;
            loop {
                if cur == self.root {
                    break None;
                }
                let cn = self.doc.node(cur);
                if let Some(s) = cn.next_sibling {
                    break Some(s);
                }
                match cn.parent {
                    Some(p) if p != self.root => cur = p,
                    _ => break None,
                }
            }
        };
        Some(n)
    }
}

#[cfg(test)]
mod validate_tests {
    use super::*;

    fn doc() -> Document {
        crate::parse("<!DOCTYPE html><ul id=l><li>one<li>two</ul><p>text<!-- c --></p>")
    }

    fn li(d: &Document) -> NodeId {
        d.descendants(Document::ROOT).find(|&n| d.element(n).is_some_and(|e| &*e.name == "li")).unwrap()
    }

    #[test]
    fn parsed_and_mutated_documents_are_valid() {
        let mut d = doc();
        assert_eq!(d.validate(), Ok(()));
        let ul = d.node(li(&d)).parent.unwrap();
        d.set_inner_html(ul, "<li>a</li><li>b<b>c</b></li>");
        let first = li(&d);
        d.detach(first);
        assert_eq!(d.validate(), Ok(()), "detached subtrees are fine");
    }

    #[test]
    fn broken_documents_are_refused() {
        let corrupt: [fn(&mut Document); 9] = [
            |d| {
                // Its own sibling: walking siblings would never end.
                let x = d.create(NodeData::Comment(String::new()));
                (d.nodes[x.index()].prev_sibling, d.nodes[x.index()].next_sibling) = (Some(x), Some(x));
            },
            |d| {
                let (x, l) = (d.create(NodeData::Comment(String::new())), li(d));
                let n = &mut d.nodes[x.index()];
                (n.parent, n.prev_sibling, n.next_sibling) = (Some(l), Some(x), Some(x));
            },
            |d| d.nodes.clear(),
            |d| d.nodes[1].parent = Some(NodeId(9999)),
            |d| {
                let l = li(d);
                d.nodes[l.index()].parent = Some(l);
            },
            |d| {
                // A parent cycle between two elements.
                let l = li(d);
                let ul = d.nodes[l.index()].parent.unwrap();
                d.nodes[ul.index()].parent = Some(l);
            },
            |d| {
                // A sibling loop.
                let l = li(d);
                let next = d.nodes[l.index()].next_sibling.unwrap();
                d.nodes[next.index()].next_sibling = Some(l);
            },
            |d| d.nodes[0].data = NodeData::Text("x".into()),
            |d| {
                let l = li(d);
                d.nodes[l.index()].prev_sibling = Some(NodeId(0));
            },
        ];
        for (i, f) in corrupt.iter().enumerate() {
            let mut d = doc();
            f(&mut d);
            assert!(d.validate().is_err(), "corruption {i} went unnoticed");
        }
    }
}
