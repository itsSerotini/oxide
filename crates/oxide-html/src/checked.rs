//! Checkedness of checkboxes and radio buttons, and selectedness of options. The
//! `checked` and `selected` attributes are only the defaults: once the user or a script
//! has chosen, the choice is the control's own state.

use crate::{Document, NodeId};

impl Document {
    /// Whether an `<input>` is checked, or an `<option>` was chosen.
    pub fn is_checked(&self, n: NodeId) -> bool {
        self.checked.get(&n).copied().unwrap_or_else(|| self.is_default_checked(n))
    }

    fn is_default_checked(&self, n: NodeId) -> bool {
        self.element(n).is_some_and(|e| match &*e.name {
            "input" => e.attr("checked").is_some(),
            "option" => e.attr("selected").is_some(),
            _ => false,
        })
    }

    /// Whether a text field has nothing in it.
    pub fn is_blank(&self, n: NodeId) -> bool {
        self.blank.get(&n).copied().unwrap_or_else(|| crate::form::default_value(self, n).is_empty())
    }

    /// A text field's value was set; `blank`: to nothing. Returns whether that is new.
    pub fn set_blank(&mut self, n: NodeId, blank: bool) -> bool {
        let was = self.is_blank(n);
        self.blank.insert(n, blank);
        was != blank
    }

    /// Sets a control's own state; `None` goes back to what its attribute says.
    pub fn set_checked(&mut self, n: NodeId, on: Option<bool>) {
        match on {
            Some(on) => self.checked.insert(n, on),
            None => self.checked.remove(&n),
        };
    }

    /// The option a drop-down shows: the last one chosen, else the first enabled one.
    pub fn shown_option(&self, select: NodeId) -> Option<NodeId> {
        let is_option = |n: &NodeId| self.element(*n).is_some_and(|e| &*e.name == "option");
        let mut first = None;
        let mut chosen = None;
        for o in self.descendants(select).filter(is_option) {
            if self.is_checked(o) {
                chosen = Some(o);
            } else if first.is_none() && self.element(o).is_some_and(|e| e.attr("disabled").is_none()) {
                first = Some(o);
            }
        }
        chosen.or(first)
    }

    /// Whether `:checked` matches: an option also counts when it is the one shown.
    pub fn matches_checked(&self, n: NodeId) -> bool {
        if self.is_checked(n) {
            return true;
        }
        if !self.element(n).is_some_and(|e| &*e.name == "option") {
            return false;
        }
        let mut up = self.node(n).parent;
        if up.and_then(|p| self.element(p)).is_some_and(|p| &*p.name == "optgroup") {
            up = up.and_then(|p| self.node(p).parent);
        }
        up.is_some_and(|s| {
            self.element(s)
                .is_some_and(|e| &*e.name == "select" && e.attr("multiple").is_none() && e.attr("size").is_none_or(|v| v.trim() == "1"))
                && self.shown_option(s) == Some(n)
        })
    }

    /// Gives the copy of a subtree (as [`Document::clone_node`] made it) the state of the
    /// original.
    pub fn copy_checked(&mut self, from: NodeId, to: NodeId) {
        if self.checked.is_empty() {
            return;
        }
        let with_self = |d: &Self, n: NodeId| std::iter::once(n).chain(d.descendants(n)).collect::<Vec<_>>();
        for (a, b) in with_self(self, from).into_iter().zip(with_self(self, to)) {
            if let Some(on) = self.checked.get(&a).copied() {
                self.checked.insert(b, on);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn state_and_attribute_are_separate() {
        let mut d = crate::parse("<input id=i type=checkbox checked>");
        let i = d.find_element("input").unwrap();
        assert!(d.is_checked(i));
        d.set_checked(i, Some(false));
        assert!(!d.is_checked(i) && d.element(i).unwrap().attr("checked").is_some());
        let c = d.clone_node(i, true);
        d.copy_checked(i, c);
        assert!(!d.is_checked(c));
        d.set_checked(i, None);
        assert!(d.is_checked(i));
    }

    #[test]
    fn a_drop_down_shows_its_first_enabled_option() {
        let mut d = crate::parse("<select><option disabled>a<optgroup><option>b</optgroup><option>c</select>");
        let s = d.find_element("select").unwrap();
        let o: Vec<NodeId> = d.descendants(s).filter(|&n| d.element(n).is_some_and(|e| &*e.name == "option")).collect();
        assert_eq!(o.iter().map(|&n| d.matches_checked(n)).collect::<Vec<_>>(), [false, true, false]);
        d.set_checked(o[2], Some(true));
        assert_eq!(o.iter().map(|&n| d.matches_checked(n)).collect::<Vec<_>>(), [false, false, true]);
        assert_eq!(d.shown_option(s), Some(o[2]));
    }
}
