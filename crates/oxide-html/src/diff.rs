//! What changed between two states of a document. Nodes keep their ids (they are never
//! reused), so two snapshots of a page can be compared node by node; whoever has worked
//! something out for the old one (styles, layout) then only redoes what's affected.

use crate::{Document, NodeData, NodeId};

/// The nodes that differ, in the order of their ids. Nodes that only the new state has
/// aren't listed, but the old ones they were put into are.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Changes {
    /// Elements with other attributes.
    pub attrs: Vec<NodeId>,
    /// Text nodes (and comments) with other text.
    pub texts: Vec<NodeId>,
    /// Nodes in another parent, in none any more, or new in a parent the old state has.
    pub moved: Vec<NodeId>,
    /// Nodes with other children, or the same ones in another order.
    pub children: Vec<NodeId>,
    /// Elements that got a shadow root.
    pub hosts: Vec<NodeId>,
    /// Controls whose checkedness was set.
    pub checked: Vec<NodeId>,
    /// Elements with other flags ([`crate::checked::flag`]).
    pub flags: Vec<NodeId>,
    /// Text fields that became empty, or no longer are.
    pub blank: Vec<NodeId>,
    /// Scripts defined a custom element.
    pub defined: bool,
}

impl Changes {
    pub fn is_empty(&self) -> bool {
        *self == Changes::default()
    }
}

impl Document {
    /// What makes this document differ from `old`, an earlier state of it. `None`: it is
    /// another document.
    pub fn changes_since(&self, old: &Document) -> Option<Changes> {
        let mut out = Changes::default();
        if std::ptr::eq(self, old) {
            return Some(out);
        }
        if self.nodes.len() < old.nodes.len() || self.has_doctype != old.has_doctype {
            return None;
        }
        let known = |n: Option<NodeId>| n.filter(|n| n.index() < old.nodes.len());
        for (i, (a, b)) in old.nodes.iter().zip(&self.nodes).enumerate() {
            let id = NodeId(i as u32);
            match (&a.data, &b.data) {
                (NodeData::Element(x), NodeData::Element(y)) => {
                    if x.name != y.name {
                        return None;
                    }
                    if x.attrs != y.attrs || x.id != y.id || x.classes != y.classes {
                        out.attrs.push(id);
                    }
                }
                (NodeData::Text(x), NodeData::Text(y)) | (NodeData::Comment(x), NodeData::Comment(y)) => {
                    if x != y {
                        out.texts.push(id);
                    }
                }
                (NodeData::Document, NodeData::Document) | (NodeData::Doctype { .. }, NodeData::Doctype { .. }) => {}
                _ => return None,
            }
            if a.parent != b.parent {
                out.moved.push(id);
                out.children.extend(a.parent);
                out.children.extend(known(b.parent));
            } else if a.prev_sibling != b.prev_sibling || a.next_sibling != b.next_sibling {
                out.children.extend(b.parent);
            }
            if a.first_child != b.first_child || a.last_child != b.last_child {
                out.children.push(id);
            }
        }
        for (i, n) in self.nodes.iter().enumerate().skip(old.nodes.len()) {
            if known(n.parent).is_some() {
                out.moved.push(NodeId(i as u32));
                out.children.extend(n.parent);
            }
        }
        if self.shadows != old.shadows {
            // (A shadow root is never taken away.)
            if old.shadows.iter().any(|(h, r)| self.shadows.get(h) != Some(r)) {
                return None;
            }
            out.hosts.extend(self.shadows.keys().filter(|h| !old.shadows.contains_key(h) && h.index() < old.nodes.len()));
            out.hosts.sort_unstable();
        }
        if self.checked != old.checked {
            let either = old.checked.keys().chain(self.checked.keys());
            out.checked.extend(either.filter(|n| old.checked.get(n) != self.checked.get(n)));
        }
        if self.flags != old.flags {
            let either = old.flags.keys().chain(self.flags.keys());
            out.flags.extend(either.filter(|n| old.flags.get(n) != self.flags.get(n)));
        }
        if self.blank != old.blank {
            let either = old.blank.keys().chain(self.blank.keys());
            out.blank.extend(either.filter(|n| old.blank.get(n) != self.blank.get(n)));
        }
        out.defined = self.defined != old.defined;
        for list in [&mut out.children, &mut out.checked, &mut out.blank, &mut out.flags] {
            list.sort_unstable();
            list.dedup();
        }
        Some(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn by_id(d: &Document, id: &str) -> NodeId {
        (0..d.len() as u32).map(NodeId).find(|&n| d.element(n).is_some_and(|e| e.id.as_deref() == Some(id))).unwrap()
    }

    #[test]
    fn says_which_nodes_changed_and_how() {
        let old = crate::parse("<div id=a><p id=b>one</p><p id=c>two</p><p id=d></p></div><div id=e></div>");
        let id = |s| by_id(&old, s);
        let changes = |f: &dyn Fn(&mut Document)| {
            let mut new = old.clone();
            f(&mut new);
            new.changes_since(&old).unwrap()
        };
        assert!(changes(&|_| {}).is_empty());
        assert_eq!(changes(&|d| d.set_attr(id("b"), "class", "x")).attrs, [id("b")]);
        let text = old.children(id("b")).next().unwrap();
        assert_eq!(changes(&|d| d.set_data(text, "x")), Changes { texts: vec![text], ..Default::default() });
        // Another order: only the parent.
        let c = changes(&|d| _ = d.insert_before(id("a"), id("d"), Some(id("c"))));
        assert_eq!(c, Changes { children: vec![id("a")], ..Default::default() });
        let c = changes(&|d| _ = d.insert_before(id("e"), id("c"), None));
        assert_eq!(c, Changes { moved: vec![id("c")], children: vec![id("a"), id("e")], ..Default::default() });
        let c = changes(&|d| d.detach(id("c")));
        assert_eq!(c, Changes { moved: vec![id("c")], children: vec![id("a")], ..Default::default() });
        // New nodes: only the topmost.
        let c = changes(&|d| d.set_inner_html(id("e"), "<b><i>x</i></b>"));
        assert_eq!((c.moved.len(), c.children), (1, vec![id("e")]));
        let c = changes(&|d| _ = d.attach_shadow(id("e")));
        assert_eq!(c.hosts, [id("e")]);
        let c = changes(&|d| d.set_checked(id("e"), Some(true)));
        assert_eq!(c.checked, [id("e")]);
        let c = changes(&|d| _ = d.set_flag(id("e"), crate::checked::flag::TARGET, true));
        assert_eq!(c, Changes { flags: vec![id("e")], ..Default::default() });
        assert_eq!(crate::parse("<p>").changes_since(&old), None);
    }
}
