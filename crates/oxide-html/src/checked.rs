//! Checkedness of checkboxes and radio buttons, and selectedness of options. The
//! `checked` and `selected` attributes are only the defaults: once the user or a script
//! has chosen, the choice is the control's own state.

use crate::{Document, NodeId};

/// What else a control or element can be, besides what its attributes say. The page's process
/// works these out; styles and layout go by them.
pub mod flag {
    /// Its value doesn't do (`:invalid`); also of a form or group with such a control.
    pub const INVALID: u16 = 1;
    /// `:indeterminate`.
    pub const INDETERMINATE: u16 = 1 << 1;
    /// A `<select>` a script took every choice from.
    pub const UNCHOSEN: u16 = 1 << 2;
    /// What the address's `#fragment` names (`:target`).
    pub const TARGET: u16 = 1 << 3;
    /// A popover that shows (`:popover-open`).
    pub const POPOVER: u16 = 1 << 4;
    /// Outside what `min` and `max` allow (`:out-of-range`).
    pub const OUT_OF_RANGE: u16 = 1 << 5;
    /// The user has changed it, or tried to send it (`:user-invalid`).
    pub const TRIED: u16 = 1 << 6;
    /// A script found its value wanting (`setCustomValidity`).
    pub const CUSTOM: u16 = 1 << 7;
    /// The entry of a list box the keyboard is at.
    pub const CURRENT: u16 = 1 << 8;
}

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

    pub fn has_flag(&self, n: NodeId, flag: u16) -> bool {
        self.flags.get(&n).is_some_and(|f| f & flag != 0)
    }

    /// Returns whether that is new.
    pub fn set_flag(&mut self, n: NodeId, flag: u16, on: bool) -> bool {
        let was = self.flags.get(&n).copied().unwrap_or(0);
        let now = if on { was | flag } else { was & !flag };
        if now == 0 {
            self.flags.remove(&n)
        } else {
            self.flags.insert(n, now)
        };
        was != now
    }

    /// The nodes that have any of these.
    pub fn flagged(&self, flags: u16) -> impl Iterator<Item = NodeId> + '_ {
        self.flags.iter().filter(move |(_, f)| **f & flags != 0).map(|(n, _)| *n)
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
        if self.has_flag(select, flag::UNCHOSEN) {
            return None;
        }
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
                && self.may_be_first(n, s)
                && self.shown_option(s) == Some(n)
        })
    }

    /// Whether an option is enabled and none before it in its select is, as only the first
    /// such one is shown unasked. (Going by the ones just before it, a long list is looked at
    /// once in all, and not once for each option.)
    fn may_be_first(&self, n: NodeId, select: NodeId) -> bool {
        let enabled = |n: NodeId| self.element(n).is_some_and(|e| &*e.name == "option" && e.attr("disabled").is_none());
        if !enabled(n) {
            return false;
        }
        let mut at = n;
        loop {
            while let Some(before) = self.node(at).prev_sibling {
                if enabled(before) || self.descendants(before).any(enabled) {
                    return false;
                }
                at = before;
            }
            match self.node(at).parent {
                Some(p) if p != select => at = p,
                _ => return true,
            }
        }
    }

    /// Gives the copy of a subtree (as [`Document::clone_node`] made it) the state of the
    /// original.
    pub fn copy_checked(&mut self, from: NodeId, to: NodeId) {
        if self.checked.is_empty() && self.flags.is_empty() {
            return;
        }
        let with_self = |d: &Self, n: NodeId| std::iter::once(n).chain(d.descendants(n)).collect::<Vec<_>>();
        for (a, b) in with_self(self, from).into_iter().zip(with_self(self, to)) {
            if let Some(on) = self.checked.get(&a).copied() {
                self.checked.insert(b, on);
            }
            for f in [flag::INDETERMINATE, flag::UNCHOSEN] {
                if self.has_flag(a, f) {
                    self.set_flag(b, f, true);
                }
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

    /// Every option of a long list is asked: that takes no look at all of them each time.
    #[test]
    fn long_lists_are_quick() {
        for (start, first) in [("", 0), ("<option>a", 0), ("<option disabled>a", 1)] {
            let rest = if start.contains("disabled") { "<option disabled>b" } else { "<option>b" };
            let d = crate::parse(&format!("<select>{start}{}<option>z</select>", rest.repeat(60_000)));
            let s = d.find_element("select").unwrap();
            let o: Vec<NodeId> = d.descendants(s).filter(|&n| d.element(n).is_some_and(|e| &*e.name == "option")).collect();
            let begun = std::time::Instant::now();
            let on: Vec<usize> = (0..o.len()).filter(|&i| d.matches_checked(o[i])).collect();
            assert_eq!(on, [if first == 0 { 0 } else { o.len() - 1 }]);
            assert!(begun.elapsed().as_secs() < 5, "{:?}", begun.elapsed());
        }
    }
}
