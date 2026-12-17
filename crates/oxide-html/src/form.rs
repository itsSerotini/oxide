//! Form-control state that is not part of the DOM tree: the "dirty" values of text
//! fields (what the user typed or a script assigned to `.value`), plus the focused
//! element and its caret. The page thread owns it; layout reads it to draw values and
//! the caret.

use std::collections::HashMap;

use crate::{Document, NodeId};

#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct FormState {
    /// Values that differ from the default (`value` attribute / textarea text).
    pub values: HashMap<NodeId, String>,
    /// The focused element (any focusable element, not only text fields).
    pub focus: Option<NodeId>,
    /// Caret position in the focused field, in chars.
    pub caret: usize,
    /// The other end of the focused field's selection (`None`: nothing selected).
    #[serde(default)]
    pub anchor: Option<usize>,
    /// Text being composed with an input method (IME), shown at the caret until it's
    /// committed.
    #[serde(default)]
    pub preedit: Option<String>,
}

impl FormState {
    /// The current value of a text control: its dirty value, else its default.
    pub fn value(&self, doc: &Document, n: NodeId) -> String {
        if let Some(v) = self.values.get(&n) {
            return v.clone();
        }
        default_value(doc, n)
    }

    /// The selected range (start, end) in `n`, if it's focused and has a selection.
    pub fn selection_in(&self, n: NodeId) -> Option<(usize, usize)> {
        let a = self.anchor.filter(|_| self.focus == Some(n))?;
        (a != self.caret).then(|| (a.min(self.caret), a.max(self.caret)))
    }

    /// The caret if `n` is the focused element.
    pub fn caret_in(&self, n: NodeId) -> Option<usize> {
        (self.focus == Some(n)).then_some(self.caret)
    }
}

/// The value a control has before anyone types into it.
pub fn default_value(doc: &Document, n: NodeId) -> String {
    match doc.element(n) {
        Some(e) if &*e.name == "textarea" => doc.text_content(n),
        Some(e) => e.attr("value").unwrap_or("").to_string(),
        None => String::new(),
    }
}

/// Whether `n` is an editable text control (`<textarea>` or a text-like `<input>`).
pub fn is_text_field(doc: &Document, n: NodeId) -> bool {
    let Some(e) = doc.element(n) else { return false };
    if e.attr("disabled").is_some() || e.attr("readonly").is_some() {
        return false;
    }
    match &*e.name {
        "textarea" => true,
        "input" => matches!(
            e.attr("type").map(str::to_ascii_lowercase).as_deref(),
            None | Some("" | "text" | "search" | "email" | "url" | "tel" | "password" | "number")
        ),
        _ => false,
    }
}

/// Whether `n` can take focus by click or Tab (simplified HTML focusability).
pub fn is_focusable(doc: &Document, n: NodeId) -> bool {
    let Some(e) = doc.element(n) else { return false };
    if e.attr("disabled").is_some() || !doc.is_connected(n) {
        return false;
    }
    if let Some(t) = e.attr("tabindex") {
        return t.trim().parse::<i32>().is_ok_and(|i| i >= 0) || !matches!(&*e.name, "div" | "span");
    }
    match &*e.name {
        "a" | "area" => e.attr("href").is_some(),
        "input" => !e.attr("type").is_some_and(|t| t.eq_ignore_ascii_case("hidden")),
        "button" | "select" | "textarea" | "summary" | "iframe" => true,
        _ => e.attr("contenteditable").is_some_and(|v| v.is_empty() || v.eq_ignore_ascii_case("true")),
    }
}

/// The text shown for a password field.
pub fn mask(value: &str) -> String {
    "•".repeat(value.chars().count())
}

/// Whether `n` is a password input (its value is drawn masked).
pub fn is_password(doc: &Document, n: NodeId) -> bool {
    doc.element(n).is_some_and(|e| &*e.name == "input" && e.attr("type").is_some_and(|t| t.eq_ignore_ascii_case("password")))
}
