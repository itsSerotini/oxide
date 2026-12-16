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
    Doctype { name: String },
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

/// A parsed document. Node 0 is always the document node.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct Document {
    pub(crate) nodes: Vec<Node>,
    /// Whether a standards-mode doctype was seen (no quirks mode yet).
    pub has_doctype: bool,
}

impl Default for Document {
    fn default() -> Self {
        Self::new()
    }
}

impl Document {
    pub const ROOT: NodeId = NodeId(0);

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
        Self { nodes, has_doctype: false }
    }

    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.nodes.len() <= 1
    }

    pub fn node(&self, id: NodeId) -> &Node {
        &self.nodes[id.index()]
    }

    pub fn node_mut(&mut self, id: NodeId) -> &mut Node {
        &mut self.nodes[id.index()]
    }

    pub fn element(&self, id: NodeId) -> Option<&ElementData> {
        self.node(id).element()
    }

    /// Creates a detached node.
    pub fn create(&mut self, data: NodeData) -> NodeId {
        let id = NodeId(self.nodes.len() as u32);
        self.nodes.push(Node {
            parent: None,
            first_child: None,
            last_child: None,
            prev_sibling: None,
            next_sibling: None,
            data,
        });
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
            && let NodeData::Text(t) = &mut self.nodes[last.index()].data {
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
    pub fn descendants(&self, id: NodeId) -> Descendants<'_> {
        Descendants { doc: self, root: id, next: self.node(id).first_child }
    }

    pub fn ancestors(&self, id: NodeId) -> impl Iterator<Item = NodeId> + '_ {
        std::iter::successors(self.node(id).parent, |&p| self.node(p).parent)
    }

    pub fn parent_element(&self, id: NodeId) -> Option<NodeId> {
        self.node(id).parent.filter(|&p| self.node(p).is_element())
    }

    pub fn prev_element_sibling(&self, id: NodeId) -> Option<NodeId> {
        std::iter::successors(self.node(id).prev_sibling, |&s| self.node(s).prev_sibling)
            .find(|&s| self.node(s).is_element())
    }

    pub fn next_element_sibling(&self, id: NodeId) -> Option<NodeId> {
        std::iter::successors(self.node(id).next_sibling, |&s| self.node(s).next_sibling)
            .find(|&s| self.node(s).is_element())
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
                NodeData::Doctype { name } => {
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
}

impl Iterator for Descendants<'_> {
    type Item = NodeId;
    fn next(&mut self) -> Option<NodeId> {
        let n = self.next?;
        let node = self.doc.node(n);
        self.next = if let Some(c) = node.first_child {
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
