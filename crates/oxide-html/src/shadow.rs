//! Shadow DOM: shadow roots, slots and the flat tree.
//!
//! A shadow root is a stand-in element (`oxide-shadow-root`) with no parent, linked
//! to its host through [`Document`]'s shadow maps, so ordinary tree operations never
//! reach into it: `descendants(ROOT)` and selectors see only the document tree.
//!
//! Rendering uses the *flat tree* instead ([`Document::flat_children`]): a host's
//! children are its shadow root's children, and a `<slot>` in a shadow tree stands for
//! the host children assigned to it (by their `slot` attribute; unnamed slots take the
//! rest), or its own children when none are.

use crate::dom::{Document, NodeData, NodeId};

/// The stand-in element name of shadow roots.
pub const SHADOW_ROOT_NAME: &str = "oxide-shadow-root";

/// On a shadow root from the page's HTML (`<template shadowrootmode>`): its mode.
pub const DECLARED_SHADOW: &str = "shadowrootmode";

/// Whether an element can have a shadow root: a custom one, or one of a few others.
pub fn can_host_shadow(name: &str) -> bool {
    const HOSTS: &[&str] = &[
        "article",
        "aside",
        "blockquote",
        "body",
        "div",
        "footer",
        "h1",
        "h2",
        "h3",
        "h4",
        "h5",
        "h6",
        "header",
        "main",
        "nav",
        "p",
        "section",
        "span",
    ];
    name.contains('-') || HOSTS.contains(&name)
}

impl Document {
    /// Gives `host` a shadow root (or returns the one it has).
    pub fn attach_shadow(&mut self, host: NodeId) -> NodeId {
        if let Some(r) = self.shadow_root(host) {
            return r;
        }
        let root = self.create_element(SHADOW_ROOT_NAME);
        self.shadows.insert(host, root);
        self.hosts.insert(root, host);
        root
    }

    pub fn shadow_root(&self, host: NodeId) -> Option<NodeId> {
        self.shadows.get(&host).copied()
    }

    /// The host of a shadow root.
    pub fn shadow_host(&self, root: NodeId) -> Option<NodeId> {
        self.hosts.get(&root).copied()
    }

    /// Everything under `id` with what is in the shadow trees there: a host's shadow tree
    /// comes before its children.
    pub fn descendants_and_shadows(&self, id: NodeId) -> impl Iterator<Item = NodeId> + '_ {
        let mut open = vec![self.descendants(id)];
        std::iter::from_fn(move || {
            loop {
                let Some(n) = open.last_mut()?.next() else {
                    open.pop();
                    continue;
                };
                if let Some(root) = self.shadow_root(n) {
                    open.push(self.descendants(root));
                }
                return Some(n);
            }
        })
    }

    /// Every shadow host (in no particular order).
    pub fn shadow_hosts(&self) -> impl Iterator<Item = NodeId> + '_ {
        self.shadows.keys().copied()
    }

    /// Whether the document has any shadow roots (most don't: fast paths skip work).
    pub fn has_shadow_roots(&self) -> bool {
        !self.shadows.is_empty()
    }

    /// The root of `node`'s tree: the document, a shadow root, or a detached subtree's
    /// top node.
    pub fn tree_root(&self, node: NodeId) -> NodeId {
        self.ancestors(node).last().unwrap_or(node)
    }

    /// Whether `node` is in the document, following shadow roots to their hosts.
    pub fn is_shadow_connected(&self, node: NodeId) -> bool {
        let mut cur = node;
        // Bounded: validated documents have no host cycles, but stay safe regardless.
        for _ in 0..=self.shadows.len() {
            let top = self.tree_root(cur);
            if top == Document::ROOT {
                return true;
            }
            match self.shadow_host(top) {
                Some(h) => cur = h,
                None => return false,
            }
        }
        false
    }

    /// Whether `ancestor` is `node` or an ancestor of it, counting a shadow root's host
    /// as its parent ("host-including inclusive ancestor").
    pub fn is_host_including_ancestor(&self, ancestor: NodeId, node: NodeId) -> bool {
        // Scripts build deep trees one new element at a time: a node with nothing in it is
        // above no other, and that needs no walk up the tree.
        if self.node(ancestor).first_child.is_none() && self.shadow_root(ancestor).is_none() {
            return ancestor == node;
        }
        if !self.has_shadow_roots() {
            return self.is_inclusive_ancestor(ancestor, node);
        }
        let mut cur = node;
        for _ in 0..=self.shadows.len() {
            if self.is_inclusive_ancestor(ancestor, cur) {
                return true;
            }
            match self.shadow_host(self.tree_root(cur)) {
                Some(h) => cur = h,
                None => return false,
            }
        }
        false
    }

    /// A `<slot>` that's inside a shadow tree, and that tree's host.
    fn slot_host(&self, slot: NodeId) -> Option<NodeId> {
        let e = self.element(slot)?;
        if &*e.name != "slot" {
            return None;
        }
        self.shadow_host(self.tree_root(slot))
    }

    /// The host children assigned to `slot` (empty for anything but a slot in a shadow
    /// tree). Named slots take children whose `slot` attribute matches; the default
    /// slot takes the others (text included). The first slot of a name wins.
    pub fn assigned_nodes(&self, slot: NodeId) -> Vec<NodeId> {
        let Some(host) = self.slot_host(slot) else { return Vec::new() };
        let name = self.element(slot).and_then(|e| e.attr("name")).unwrap_or("");
        let root = self.shadow_root(host).expect("a slot host has a shadow root");
        let first =
            self.descendants(root).find(|&n| self.element(n).is_some_and(|e| &*e.name == "slot" && e.attr("name").unwrap_or("") == name));
        if first != Some(slot) {
            return Vec::new();
        }
        self.children(host)
            .filter(|&c| match &self.node(c).data {
                NodeData::Element(e) => e.attr("slot").unwrap_or("") == name,
                NodeData::Text(_) => name.is_empty(),
                _ => false,
            })
            .collect()
    }

    /// The slot a host child is assigned to, if any.
    pub fn assigned_slot(&self, node: NodeId) -> Option<NodeId> {
        let host = self.node(node).parent?;
        let root = self.shadow_root(host)?;
        let name = match &self.node(node).data {
            NodeData::Element(e) => e.attr("slot").unwrap_or(""),
            NodeData::Text(_) => "",
            _ => return None,
        };
        self.descendants(root).find(|&n| self.element(n).is_some_and(|e| &*e.name == "slot" && e.attr("name").unwrap_or("") == name))
    }

    /// Every slot of `host`'s shadow tree, with what is assigned to it.
    pub fn assignment(&self, host: NodeId) -> Vec<(NodeId, Vec<NodeId>)> {
        let Some(root) = self.shadow_root(host) else { return Vec::new() };
        let mut out: Vec<(NodeId, Vec<NodeId>)> = Vec::new();
        let mut named: std::collections::HashMap<&str, usize> = Default::default();
        for s in self.descendants(root) {
            if let Some(e) = self.element(s).filter(|e| &*e.name == "slot") {
                named.entry(e.attr("name").unwrap_or("")).or_insert(out.len());
                out.push((s, Vec::new()));
            }
        }
        if out.is_empty() {
            return out;
        }
        for c in self.children(host) {
            let name = match &self.node(c).data {
                NodeData::Element(e) => e.attr("slot").unwrap_or(""),
                NodeData::Text(_) => "",
                _ => continue,
            };
            if let Some(&i) = named.get(name) {
                out[i].1.push(c);
            }
        }
        out
    }

    /// The slots a node is shown through: the one it is assigned to, the one that slot is
    /// assigned to if it is itself given to another shadow tree, and so on.
    pub fn slots_of(&self, node: NodeId) -> impl Iterator<Item = NodeId> + '_ {
        std::iter::successors(self.assigned_slot(node), |&s| self.assigned_slot(s)).take(self.shadows.len())
    }

    /// Children in the flat tree (what's rendered): a host shows its shadow root's
    /// children, a slot its assigned nodes (or, with none, its own children).
    pub fn flat_children(&self, node: NodeId) -> Vec<NodeId> {
        if let Some(root) = self.shadow_root(node) {
            return self.children(root).collect();
        }
        if self.has_shadow_roots() && self.slot_host(node).is_some() {
            let assigned = self.assigned_nodes(node);
            if !assigned.is_empty() {
                return assigned;
            }
        }
        self.children(node).collect()
    }

    /// Pre-order flat-tree traversal of `node`'s subtree, excluding `node`.
    pub fn flat_descendants(&self, node: NodeId) -> Vec<NodeId> {
        let mut out = Vec::new();
        let mut stack: Vec<NodeId> = self.flat_children(node).into_iter().rev().collect();
        // A flat tree can't revisit nodes in a valid document; the bound keeps a broken
        // one from looping.
        while let Some(n) = stack.pop() {
            if out.len() > self.len() {
                break;
            }
            out.push(n);
            stack.extend(self.flat_children(n).into_iter().rev());
        }
        out
    }

    /// Every text node and `<iframe>` in the order the flat tree has them. Unlike
    /// [`Self::flat_descendants`] it takes no longer than the document is large, whatever its
    /// slots are like.
    pub fn flat_texts(&self) -> Vec<NodeId> {
        let wanted = |n: NodeId| match &self.node(n).data {
            NodeData::Text(_) => true,
            NodeData::Element(e) => &*e.name == "iframe",
            _ => false,
        };
        if !self.has_shadow_roots() {
            return self.descendants(Document::ROOT).filter(|&n| wanted(n)).collect();
        }
        let mut assigned: std::collections::HashMap<NodeId, Vec<NodeId>> = Default::default();
        for (&host, &root) in &self.shadows {
            let mut slots: std::collections::HashMap<&str, NodeId> = Default::default();
            for n in self.descendants(root) {
                if let Some(e) = self.element(n).filter(|e| &*e.name == "slot") {
                    slots.entry(e.attr("name").unwrap_or("")).or_insert(n);
                }
            }
            for c in self.children(host).filter(|_| !slots.is_empty()) {
                let name = match &self.node(c).data {
                    NodeData::Element(e) => e.attr("slot").unwrap_or(""),
                    NodeData::Text(_) => "",
                    _ => continue,
                };
                if let Some(&slot) = slots.get(name) {
                    assigned.entry(slot).or_default().push(c);
                }
            }
        }
        let mut out = Vec::new();
        let mut stack = vec![Document::ROOT];
        let mut left = 2 * self.len();
        while let Some(n) = stack.pop() {
            if left == 0 {
                break;
            }
            left -= 1;
            if wanted(n) {
                out.push(n);
            }
            let from = stack.len();
            match assigned.get(&n) {
                Some(nodes) => stack.extend(nodes),
                None => stack.extend(self.children(self.shadow_root(n).unwrap_or(n))),
            }
            stack[from..].reverse();
        }
        out
    }

    /// The flat-tree parent: the slot a host child is assigned to, the host of a
    /// shadow root's child, or the DOM parent.
    pub fn flat_parent(&self, node: NodeId) -> Option<NodeId> {
        let parent = self.node(node).parent?;
        if self.has_shadow_roots() {
            if self.shadow_root(parent).is_some() {
                // A host child: rendered only through a slot.
                return self.assigned_slot(node);
            }
            if let Some(host) = self.shadow_host(parent) {
                return Some(host);
            }
        }
        Some(parent)
    }

    /// Checks the shadow maps of an untrusted document: every root is a detached
    /// stand-in element owned by one host, and following hosts never loops.
    pub(crate) fn validate_shadows(&self) -> Result<(), String> {
        let n = self.len();
        if self.shadows.len() != self.hosts.len() {
            return Err("shadow maps disagree".into());
        }
        // Nodes from where the way up is known to end, so that each is walked once.
        let mut clear = std::collections::HashSet::new();
        let mut on_path = std::collections::HashSet::new();
        for (&host, &root) in &self.shadows {
            if host.index() >= n || root.index() >= n {
                return Err("shadow root outside the document".into());
            }
            if self.shadow_host(root) != Some(host) {
                return Err(format!("shadow root {} doesn't point back to its host", root.0));
            }
            if self.node(root).parent.is_some() || self.element(root).is_none_or(|e| &*e.name != SHADOW_ROOT_NAME) {
                return Err(format!("node {} isn't a shadow root", root.0));
            }
            if self.element(host).is_none() {
                return Err(format!("shadow host {} isn't an element", host.0));
            }
            // A host inside its own shadow tree (directly or through other hosts)
            // would make the flat tree infinite.
            let mut path = Vec::new();
            let mut at = Some(host);
            while let Some(x) = at.filter(|x| !clear.contains(x)) {
                if !on_path.insert(x) {
                    return Err(format!("shadow host {} is inside its own shadow tree", x.0));
                }
                path.push(x);
                at = self.node(x).parent.or_else(|| self.shadow_host(x));
            }
            on_path.clear();
            clear.extend(path);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn by_id(d: &Document, id: &str) -> NodeId {
        (0..d.len() as u32).map(NodeId).find(|&n| d.element(n).is_some_and(|e| e.id.as_deref() == Some(id))).unwrap()
    }

    #[test]
    fn shadow_trees_connect_through_their_host_and_refuse_cycles() {
        let mut d = crate::parse("<div id=host></div>");
        let host = by_id(&d, "host");
        let root = d.attach_shadow(host);
        assert_eq!(d.attach_shadow(host), root, "one shadow root per host");
        d.set_inner_html(root, "<p id=inner></p>");
        let inner = by_id(&d, "inner");
        assert!(d.is_connected(inner));
        assert!(!d.descendants(Document::ROOT).any(|n| n == inner), "document walks don't enter shadow trees");
        assert_eq!(d.flat_parent(inner), Some(host));
        assert!(d.validate().is_ok());
        // A host can't go into its own shadow tree, and a shadow root can't be inserted.
        assert!(!d.insert_before(inner, host, None));
        assert!(!d.insert_before(host, root, None));
        // Without children of its own, a host is still above what its shadow tree holds.
        let bare = d.create_element("div");
        let shadow = d.attach_shadow(bare);
        let leaf = d.create_element("p");
        assert!(d.insert_before(shadow, leaf, None));
        assert!(!d.insert_before(leaf, bare, None));
        assert!(!d.insert_before(leaf, leaf, None));
        // A renderer could still send such a document: it's refused.
        let mut bad = d.clone();
        bad.detach(host);
        bad.append(inner, host);
        assert!(bad.validate().unwrap_err().contains("inside its own shadow tree"));
        let mut bad = d.clone();
        bad.hosts.insert(NodeId(0), host);
        assert!(bad.validate().is_err(), "maps must agree");
    }
}
